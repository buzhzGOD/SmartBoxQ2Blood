package local.smartboxq2.launcher;

import android.content.pm.PackageManager;
import android.os.ParcelFileDescriptor;
import android.util.Base64;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

import moe.shizuku.server.IRemoteProcess;
import moe.shizuku.server.IShizukuService;
import rikka.shizuku.Shizuku;

/**
 * Тонкий мост к Shizuku: только проверка разрешения и запуск argv без shell-строки.
 * Ответ exec: "код\nbase64(stdout)\nbase64(stderr)".
 */
public final class ShizukuBridge {
    private static final int PERMISSION_REQUEST_CODE = 0x5132;

    private ShizukuBridge() {}

    public static int status() {
        try {
            if (!Shizuku.pingBinder()) {
                return 0;
            }
            return Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED ? 2 : 1;
        } catch (Throwable ignored) {
            return 0;
        }
    }

    public static void requestPermission() {
        try {
            if (Shizuku.pingBinder()) {
                Shizuku.requestPermission(PERMISSION_REQUEST_CODE);
            }
        } catch (Throwable ignored) {
        }
    }

    public static String exec(String[] cmd, long timeoutMs) {
        try {
            if (status() != 2) {
                return encode(125, "", "Разрешение Shizuku не выдано");
            }
            IShizukuService service = IShizukuService.Stub.asInterface(Shizuku.getBinder());
            if (service == null) {
                return encode(125, "", "Служба Shizuku недоступна");
            }
            IRemoteProcess process = service.newProcess(cmd, null, null);
            if (process == null) {
                return encode(125, "", "Shizuku не создал процесс");
            }
            ByteArrayOutputStream stdout = new ByteArrayOutputStream();
            ByteArrayOutputStream stderr = new ByteArrayOutputStream();
            ParcelFileDescriptor outFd = process.getInputStream();
            ParcelFileDescriptor errFd = process.getErrorStream();
            Thread outReader = new Thread(() -> drain(outFd, stdout), "q2-stdout");
            Thread errReader = new Thread(() -> drain(errFd, stderr), "q2-stderr");
            outReader.setDaemon(true);
            errReader.setDaemon(true);
            outReader.start();
            errReader.start();
            int code;
            if (process.waitForTimeout(timeoutMs, "MILLISECONDS")) {
                code = process.waitFor();
                try {
                    process.destroy();
                } catch (Throwable ignored) {
                }
            } else {
                try {
                    process.destroy();
                } catch (Throwable ignored) {
                }
                code = 124;
            }
            outReader.join(2000);
            errReader.join(2000);
            String errText = code == 124
                    ? "Превышен таймаут команды"
                    : stderr.toString(StandardCharsets.UTF_8.name());
            return encode(code, stdout.toString(StandardCharsets.UTF_8.name()), errText);
        } catch (Throwable error) {
            return encode(125, "", String.valueOf(error.getMessage() == null ? error.getClass().getSimpleName() : error.getMessage()));
        }
    }

    private static void drain(ParcelFileDescriptor descriptor, ByteArrayOutputStream target) {
        if (descriptor == null) {
            return;
        }
        try (InputStream stream = new ParcelFileDescriptor.AutoCloseInputStream(descriptor)) {
            byte[] buffer = new byte[8192];
            int read;
            while ((read = stream.read(buffer)) != -1) {
                synchronized (target) {
                    target.write(buffer, 0, read);
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private static String encode(int code, String stdout, String stderr) {
        return code + "\n"
                + Base64.encodeToString(stdout.getBytes(StandardCharsets.UTF_8), Base64.NO_WRAP) + "\n"
                + Base64.encodeToString(stderr.getBytes(StandardCharsets.UTF_8), Base64.NO_WRAP);
    }
}
