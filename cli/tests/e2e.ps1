param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [Parameter(Mandatory = $true)][string]$FakeAdb,
    [Parameter(Mandatory = $true)][string]$Profile,
    [Parameter(Mandatory = $true)][string]$WorkDir
)

$ErrorActionPreference = 'Stop'
$fail = 0
function Check([string]$name, [bool]$cond) {
    if ($cond) { Write-Host "ok $name" } else { Write-Host "FAIL $name"; $script:fail++ }
}
function Run([string[]]$argv) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    if ($psi.PSObject.Properties.Name -contains 'ArgumentList') {
        foreach ($arg in $argv) { $psi.ArgumentList.Add($arg) }
    } else {
        $psi.Arguments = ($argv | ForEach-Object { '"' + $_.Replace('"', '\"') + '"' }) -join ' '
    }
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [Text.Encoding]::UTF8
    $p = [Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEnd()
    $err = $p.StandardError.ReadToEnd()
    $p.WaitForExit()
    [pscustomobject]@{ Code = $p.ExitCode; Out = $out; Err = $err }
}

$isWindowsPlatform = [Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT
if ($isWindowsPlatform) { throw 'Run this fake-ADB e2e on a POSIX host with PowerShell 7.' }
$Exe = (Resolve-Path $Exe).Path
$fakeOrig = (Resolve-Path $FakeAdb).Path
$Profile = (Resolve-Path $Profile).Path
$WorkDir = [IO.Path]::GetFullPath($WorkDir)
if (Test-Path -LiteralPath $WorkDir) {
    if (-not (Test-Path -LiteralPath $WorkDir -PathType Container)) {
        throw "WorkDir must be a directory: $WorkDir"
    }
    if (@(Get-ChildItem -LiteralPath $WorkDir -Force).Count -gt 0) {
        throw "WorkDir must be empty; refusing to remove its contents: $WorkDir"
    }
} else {
    New-Item -ItemType Directory -Path $WorkDir | Out-Null
}
Remove-Item Env:FAKE_ADB_STATE -ErrorAction SilentlyContinue
Remove-Item Env:FAKE_ADB_DISABLED -ErrorAction SilentlyContinue
$FakeAdb = Join-Path $WorkDir 'fake-adb.sh'
Copy-Item -LiteralPath $fakeOrig -Destination $FakeAdb
& chmod +x $FakeAdb
if ($LASTEXITCODE -ne 0) { throw 'Could not mark fake-adb.sh executable.' }
$statePath = "/tmp/smartbox-q2-e2e-$PID"
$env:FAKE_ADB_STATE = $statePath
$env:FAKE_ADB_HOME = 'com.example.home'
$env:FAKE_ADB_HOME_AFTER_FIRST = ''
$homeMarker = "$statePath.home-seen"
foreach ($p in @($statePath, "$statePath.tmp", $homeMarker)) {
    if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force }
}

$r = Run @('--version')
Check 'version' ($r.Code -eq 0 -and $r.Out -match 'smartbox-q2 0\.2\.0')

$r = Run @('profile-validate', $Profile)
Check 'validate' ($r.Code -eq 0 -and $r.Out -match 'golden-q2-profile')

$r = Run @('devices', '--adb-path', $FakeAdb)
Check 'devices' ($r.Code -eq 0 -and $r.Out -match 'Q2GOLDEN0001\s+device\s+Q2')

$r = Run @('doctor', '--adb-path', $FakeAdb)
Check 'doctor' ($r.Code -eq 0 -and $r.Out -match 'Android Debug Bridge' -and $r.Out -match 'Q2GOLDEN0001')

$r = Run @('plan', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--profile', $Profile)
Check 'plan token' ($r.Code -eq 0 -and $r.Out -match 'Verification token: E031AB1C86DD' -and $r.Out -match 'disable-user --user 0 com\.example\.ads')
Write-Host $r.Out

$r = Run @('plan', "--adb-path=$FakeAdb", '--serial=Q2GOLDEN0001', "--profile=$Profile")
Check 'plan equals-form flags' ($r.Code -eq 0 -and $r.Out -match 'Verification token: E031AB1C86DD')

$r = Run @('plan', '--adb-path', $FakeAdb, '--serial', '--profile', $Profile)
Check 'flag missing value' ($r.Code -eq 2 -and $r.Err -match '--serial')

$r = Run @('devices', '--adb-path', $FakeAdb, 'extra')
Check 'extra positional rejected' ($r.Code -eq 2 -and $r.Err -match 'extra')

$r = Run @('apply', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply=true')
Check 'apply flag rejects value' ($r.Code -eq 2 -and $r.Err -match '--apply')

$r = Run @('plan', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply')
Check 'unexpected flag rejected' ($r.Code -eq 2 -and $r.Err -match '--apply')

$r = Run @('doctor', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001')
Check 'doctor rejects serial' ($r.Code -eq 2 -and $r.Err -match '--serial')

$r = Run @('plan', '--adb-path', $FakeAdb, '--serial', 'WRONG', '--profile', $Profile)
Check 'plan unknown serial' ($r.Code -eq 2 -and $r.Err -match 'WRONG')
Write-Host $r.Err

$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001', '--profile', $Profile)
Check 'apply dry-run' ($r.Code -eq 0 -and $r.Out -match '--apply')

$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply', '--token', 'BAD')
Check 'apply bad token' ($r.Code -eq 2 -and $r.Err -match 'token')

$env:FAKE_ADB_HOME = 'com.android.launcher3'
$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply', '--token', 'E031AB1C86DD')
Check 'apply rejects stale snapshot token' ($r.Code -eq 2 -and $r.Err -match 'token')
$env:FAKE_ADB_HOME = 'com.example.home'
if (Test-Path -LiteralPath $homeMarker) { Remove-Item -LiteralPath $homeMarker -Force }
$env:FAKE_ADB_HOME_AFTER_FIRST = 'com.android.launcher3'
$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply', '--token', 'E031AB1C86DD')
Check 'apply rejects state changing during confirmation' ($r.Code -eq 2 -and $r.Err -match 'состояние устройства изменилось')
Remove-Item Env:FAKE_ADB_HOME_AFTER_FIRST -ErrorAction SilentlyContinue
if (Test-Path -LiteralPath $homeMarker) { Remove-Item -LiteralPath $homeMarker -Force }

Check 'stale apply creates no backup' (@(Get-ChildItem $WorkDir -Recurse -Filter 'manifest.json').Count -eq 0)

$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply', '--token', 'E031AB1C86DD')
Check 'apply ok' ($r.Code -eq 0 -and $r.Out -match 'backups')
Write-Host $r.Out

$manifest = Get-ChildItem $WorkDir -Recurse -Filter 'manifest.json' | Select-Object -First 1
Check 'manifest written' ($null -ne $manifest)
if ($manifest) {
    $manifestText = Get-Content -Raw -Encoding UTF8 $manifest.FullName
    $m = $manifestText | ConvertFrom-Json
    Check 'manifest apply state' ($m.kind -eq 'smartbox-q2-backup' -and $m.profileHash -eq 'e4d93bccc97bc77832790798c57eda4aa8926e21d19d72674b882ea4c676e59d' -and ($m.packages | Where-Object { $_.changed -eq $true }).Count -eq 2)
    $backupDir = Split-Path $manifest.FullName -Parent

    $r = Run @('restore', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--backup', $backupDir)
    Check 'restore dry-run' ($r.Code -eq 0 -and $r.Out -match 'Verification token: 30FE972F01FD')
    Write-Host $r.Out

    $missingAdb = Join-Path $WorkDir 'no-such-adb.exe'
    $r = Run @('restore', '--adb-path', $missingAdb, '--serial', 'Q2GOLDEN0001', '--backup', $backupDir)
    Check 'restore dry-run without adb' ($r.Code -eq 0 -and $r.Out -match 'Verification token: 30FE972F01FD')

    $r = Run @('restore', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--backup', $backupDir, '--apply', '--token', 'BAD')
    Check 'restore bad token' ($r.Code -eq 2 -and $r.Err -match 'token')

    $r = Run @('restore', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--backup', $backupDir, '--apply', '--token', '30FE972F01FD')
    Check 'restore ok' ($r.Code -eq 0)
    Write-Host $r.Out

    $r = Run @('restore', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--backup', $backupDir)
    Check 'restore nothing left' ($r.Code -eq 0 -and $r.Out -notmatch 'Verification token')
}

$rollbackRoot = Join-Path $WorkDir 'rollback-journal'
New-Item -ItemType Directory -Path $rollbackRoot | Out-Null
if (Test-Path -LiteralPath $statePath) { Remove-Item -LiteralPath $statePath -Force }
$env:FAKE_ADB_HOME = 'com.example.home'
$env:FAKE_ADB_DATA_ROOT = $rollbackRoot
$env:FAKE_ADB_FAIL_DISABLE = 'com.example.store'
$env:FAKE_ADB_BREAK_ROLLBACK_JOURNAL = '1'
$r = Run @('apply', '--adb-path', $FakeAdb, '--data-root', $rollbackRoot, '--serial', 'Q2GOLDEN0001', '--profile', $Profile, '--apply', '--token', 'E031AB1C86DD')
Check 'apply reports rollback journal failure' ($r.Code -eq 2 -and $r.Err -match 'журнал отката не обновлён' -and $r.Err -match 'changed=true')
Check 'package restored before journal failure' (@(Get-Content -LiteralPath $statePath -ErrorAction SilentlyContinue).Count -eq 0)
Remove-Item Env:FAKE_ADB_FAIL_DISABLE -ErrorAction SilentlyContinue
Remove-Item Env:FAKE_ADB_BREAK_ROLLBACK_JOURNAL -ErrorAction SilentlyContinue
$rollbackManifest = Get-ChildItem -LiteralPath $rollbackRoot -Recurse -Filter 'manifest.json' | Select-Object -First 1
Check 'rollback intent remains retryable' ($null -ne $rollbackManifest)
if ($rollbackManifest) {
    $rollbackState = Get-Content -Raw -Encoding UTF8 $rollbackManifest.FullName | ConvertFrom-Json
    $adsEntry = $rollbackState.packages | Where-Object { $_.package -eq 'com.example.ads' }
    $storeEntry = $rollbackState.packages | Where-Object { $_.package -eq 'com.example.store' }
    Check 'rollback journal preserves retryable intent' ($adsEntry.changed -eq $true -and $storeEntry.changed -eq $true)

    $rollbackBackupDir = Split-Path -Path $rollbackManifest.FullName -Parent
    & chmod u+w $rollbackBackupDir
    Check 'rollback journal directory writable for retry' ($LASTEXITCODE -eq 0)
    $r = Run @('restore', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--backup', $rollbackBackupDir, '--apply', '--token', '30FE972F01FD')
    Check 'restore retries after rollback journal failure' ($r.Code -eq 0 -and $r.Out -match 'завершено и подтверждено')
    $rollbackState = Get-Content -Raw -Encoding UTF8 $rollbackManifest.FullName | ConvertFrom-Json
    Check 'rollback retry clears journal' (@($rollbackState.packages | Where-Object { $_.changed }).Count -eq 0)
}
Remove-Item Env:FAKE_ADB_DATA_ROOT -ErrorAction SilentlyContinue

$env:FAKE_ADB_HOME = 'com.android.launcher3'
$r = Run @('diagnose', '--adb-path', $FakeAdb, '--data-root', $WorkDir, '--serial', 'Q2GOLDEN0001')
Check 'diagnose' ($r.Code -eq 0 -and $r.Out -match 'Android: 10 \(API 29\)' -and $r.Out -match 'diagnostics')
Write-Host $r.Out
$diag = Get-ChildItem $WorkDir -Recurse -Filter '*.json' | Where-Object { $_.FullName -match 'diagnostics' } | Select-Object -First 1
Check 'diagnose file' ($null -ne $diag)
if ($diag) {
    $d = Get-Content -Raw -Encoding UTF8 $diag.FullName | ConvertFrom-Json
    Check 'diagnose fields' ($d.kind -eq 'smartbox-q2-diagnostic' -and $d.serial -eq 'Q2GOLDEN0001' -and $d.currentHomePackage -eq 'com.android.launcher3' -and $d.packages.'com.example.ads'.enabled -eq $true)
}

$r = Run @('install-launcher', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--apk', (Join-Path $WorkDir 'missing.apk'))
Check 'install missing apk' ($r.Code -eq 2 -and $r.Err -match 'APK')

$notApk = Join-Path $WorkDir 'not-apk.txt'
[IO.File]::WriteAllText($notApk, 'x')
$r = Run @('install-launcher', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001', '--apk', $notApk)
Check 'install non-apk rejected' ($r.Code -eq 2 -and $r.Err -match 'APK')

$r = Run @('open-home-selector', '--adb-path', $FakeAdb, '--serial', 'Q2GOLDEN0001')
Check 'open home selector' ($r.Code -eq 0 -and $r.Out -match 'Starting: Intent')

$r = Run @('bogus')
Check 'unknown command' ($r.Code -eq 2 -and $r.Err -match 'bogus')

foreach ($p in @($statePath, "$statePath.tmp", $homeMarker)) {
    if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force }
}
Remove-Item Env:FAKE_ADB_STATE -ErrorAction SilentlyContinue
Remove-Item Env:FAKE_ADB_HOME -ErrorAction SilentlyContinue
Remove-Item Env:FAKE_ADB_HOME_AFTER_FIRST -ErrorAction SilentlyContinue
if ($fail -gt 0) { Write-Host "FAILED: $fail"; exit 1 }
Write-Host "ALL PASSED"
