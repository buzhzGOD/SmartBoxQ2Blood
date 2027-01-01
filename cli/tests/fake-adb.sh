#!/bin/sh
# fake adb shim
# State file: $FAKE_ADB_STATE (sh wrapper overrides to a clean /tmp path for forbidden chars).
state_file="/tmp/fake-adb-state"
case "${FAKE_ADB_STATE:-}" in
  ""|*[!A-Za-z0-9_./-]*) ;;
  *) state_file="$FAKE_ADB_STATE" ;;
esac
FAKE_ADB_STATE="$state_file"
if [ "$1" = "version" ]; then echo "Android Debug Bridge version 1.0.41"; echo "Version 35.0.0-fake"; exit 0; fi
if [ "$1" = "devices" ]; then echo "List of devices attached"; printf "Q2GOLDEN0001\tdevice product:q2 model:Q2 device:q2 transport_id:1\n"; exit 0; fi
if [ "$1" = "install" ]; then echo "Success"; exit 0; fi
if [ "$1" = "-s" ]; then
  if [ "$2" != "Q2GOLDEN0001" ]; then echo "error: device '$2' not found" >&2; exit 1; fi
  shift 2
fi
if [ "$1" = "shell" ]; then shift; fi
if [ $# -ge 1 ]; then
  case "$1" in
    *\ *) c="$1"; c="${c#\'}"; c="${c%\'}"; set -- $c ;;
  esac
fi
case "$1" in
  getprop)
    case "$2" in
      ro.build.version.release) echo "10" ;;
      ro.build.version.sdk) echo "29" ;;
      ro.build.fingerprint) echo "SmartBox/q2/q2:10/Q2.2026/1:user/release-keys" ;;
      ro.product.manufacturer) echo "SmartBox" ;;
      ro.product.model) echo "Q2" ;;
      ro.product.device) echo "q2" ;;
      ro.board.platform) echo "amlogic" ;;
      ro.product.cpu.abi) echo "armeabi-v7a" ;;
      *) echo "" ;;
    esac ;;
  pm)
    case "$2" in
      list)
        if [ "$3" = "packages" ]; then
          case "$4" in
            -f) echo "package:/data/app/com.example.ads-1/base.apk=com.example.ads"; echo "package:/data/app/com.example.store-1/base.apk=com.example.store"; echo "package:/system/priv-app/Settings/Settings.apk=com.android.settings"; echo "package:/data/app/com.example.home-1/base.apk=com.example.home" ;;
            -d) while IFS= read -r p; do [ -n "$p" ] && echo "package:$p"; done < "$state_file" 2>/dev/null ;;
            -e) for p in com.example.ads com.example.store com.android.settings com.example.home; do grep -qx "$p" "$state_file" 2>/dev/null || echo "package:$p"; done ;;
          esac
        fi ;;
      disable-user) pkg="$3"; pkg="${pkg#--user}"; if [ "$pkg" = "0" ]; then pkg="$4"; fi; if [ "$pkg" = "--user" ] || [ -z "$pkg" ]; then pkg="$5"; fi; if [ "${FAKE_ADB_FAIL_DISABLE:-}" = "$pkg" ]; then echo "simulated disable failure for $pkg" >&2; exit 1; fi; echo "$pkg" >> "$state_file"; echo "Package $pkg new state: disabled-user" ;;
      enable) pkg="$3"; pkg="${pkg#--user}"; if [ "$pkg" = "0" ]; then pkg="$4"; fi; if [ "$pkg" = "--user" ] || [ -z "$pkg" ]; then pkg="$5"; fi; if [ "${FAKE_ADB_BREAK_ROLLBACK_JOURNAL:-}" = "1" ]; then manifest=$(find "$FAKE_ADB_DATA_ROOT" -type f -name manifest.json -print -quit 2>/dev/null); if [ -z "$manifest" ]; then echo "no rollback manifest found" >&2; exit 1; fi; chmod u-w "$(dirname "$manifest")" || exit 1; fi; grep -vx "$pkg" "$state_file" > "$state_file.tmp" 2>/dev/null; mv "$state_file.tmp" "$state_file" 2>/dev/null; echo "Package $pkg new state: enabled" ;;
    esac ;;
  am) [ "$2" = "start" ] && echo "Starting: Intent { act=android.intent.action.MAIN cat=[android.intent.category.HOME] }" ;;
  cmd) case "$2" in package) case "$3" in resolve-activity)
    home="${FAKE_ADB_HOME:-com.android.launcher3}"
    if [ -n "${FAKE_ADB_HOME_AFTER_FIRST:-}" ]; then
      marker="${state_file}.home-seen"
      if [ -f "$marker" ]; then home="$FAKE_ADB_HOME_AFTER_FIRST"; else : > "$marker"; fi
    fi
    echo "priority=0 preferredOrder=0"
    echo "$home/.HomeActivity" ;;
    query-activities) echo "com.android.launcher3/.HomeActivity"; echo "com.example.home/.HomeActivity" ;; esac ;; esac ;;
  settings)
    if [ "$2" = "get" ] && [ "$3" = "secure" ] && [ "$4" = "default_input_method" ]; then echo "com.example.ime/.ImeService"; fi
    if [ "$2" = "get" ] && [ "$3" = "secure" ] && [ "$4" = "enabled_accessibility_services" ]; then echo "null"; fi ;;
  dumpsys)
    case "$2" in
      device_policy) echo "Current Device Policy Manager state:"; echo "Enabled Device Admins (User 0):" ;;
      activity) [ "$3" = "services" ] && echo "ACTIVITY MANAGER SERVICES (dumpsys activity services)" ;;
    esac ;;
  *) echo "unsupported fake adb command: $*" >&2; exit 1 ;;
esac
exit 0
