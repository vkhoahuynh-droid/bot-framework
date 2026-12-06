package bot.inject;

import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.MotionEvent;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintStream;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;

/**
 * Persistent on-device touch injector (no root required).
 *
 * Launch as the adb shell user:
 *   CLASSPATH=/data/local/tmp/bot-inject.jar app_process / bot.inject.Main
 *
 * Protocol (one command per stdin line, one reply per stdout line):
 *   PING                          -> OK
 *   G t:x:y t:x:y [t:x:y ...]     -> OK <elapsed_ms>
 *       First token = finger DOWN, last = UP, middle = MOVE. t is ms since DOWN
 *       (non-decreasing); x/y are display pixels.
 *   Q                             -> exits
 * Failures reply "ERR <reason>" and the injector keeps running.
 */
public final class Main {
    private static final int INJECT_MODE_ASYNC = 0;
    private static final String BOM = String.valueOf((char) 0xFEFF);

    private static Object inputManager;
    private static Method injectMethod;
    private static int touchDeviceId;

    private Main() {}

    public static void main(String[] args) throws Exception {
        try {
            Looper.prepareMainLooper();
        } catch (Throwable ignored) {
            // Not required for injection on most releases.
        }
        init();
        // Explicit UTF-8 so a BOM decodes to U+FEFF whatever the default charset is.
        BufferedReader in = new BufferedReader(
                new InputStreamReader(System.in, StandardCharsets.UTF_8));
        PrintStream out = System.out;
        out.println("READY device=" + touchDeviceId);
        out.flush();
        String line;
        while ((line = in.readLine()) != null) {
            // Text piped from Windows tools may start with a UTF-8 BOM.
            line = line.replace(BOM, "").trim();
            if (line.isEmpty()) {
                continue;
            }
            if (line.equals("Q")) {
                break;
            }
            String reply;
            try {
                reply = handle(line);
            } catch (Throwable t) {
                Throwable cause = t.getCause() != null ? t.getCause() : t;
                reply = "ERR " + cause.getClass().getSimpleName() + ": "
                        + String.valueOf(cause.getMessage()).replace('\n', ' ');
            }
            out.println(reply);
            out.flush();
        }
    }

    private static void init() throws Exception {
        Class<?> cls;
        Object mgr;
        try {
            // Android 14+
            cls = Class.forName("android.hardware.input.InputManagerGlobal");
            mgr = cls.getMethod("getInstance").invoke(null);
        } catch (ClassNotFoundException e) {
            cls = Class.forName("android.hardware.input.InputManager");
            mgr = cls.getMethod("getInstance").invoke(null);
        }
        injectMethod = cls.getMethod("injectInputEvent", InputEvent.class, int.class);
        inputManager = mgr;
        touchDeviceId = findTouchscreenDeviceId();
    }

    /** Events carry the real touchscreen's id, like a finger on the glass. */
    private static int findTouchscreenDeviceId() {
        try {
            for (int id : InputDevice.getDeviceIds()) {
                InputDevice dev = InputDevice.getDevice(id);
                if (dev != null && !dev.isVirtual()
                        && (dev.getSources() & InputDevice.SOURCE_TOUCHSCREEN)
                                == InputDevice.SOURCE_TOUCHSCREEN) {
                    return id;
                }
            }
        } catch (Throwable ignored) {
            // Fall through to the default device id.
        }
        return 0;
    }

    private static String handle(String line) throws Exception {
        if (line.equals("PING")) {
            return "OK";
        }
        if (line.startsWith("G ")) {
            return gesture(line.substring(2).trim().split("\\s+"));
        }
        return "ERR unknown command: " + (line.length() > 40 ? line.substring(0, 40) : line);
    }

    private static String gesture(String[] tokens) throws Exception {
        int n = tokens.length;
        if (n < 2) {
            return "ERR gesture needs at least 2 points";
        }
        long[] t = new long[n];
        float[] x = new float[n];
        float[] y = new float[n];
        for (int i = 0; i < n; i++) {
            String[] parts = tokens[i].split(":");
            if (parts.length != 3) {
                return "ERR bad token " + tokens[i];
            }
            t[i] = Long.parseLong(parts[0]);
            x[i] = Float.parseFloat(parts[1]);
            y[i] = Float.parseFloat(parts[2]);
            if (i > 0 && t[i] < t[i - 1]) {
                return "ERR times must be non-decreasing";
            }
        }

        long downTime = SystemClock.uptimeMillis();
        for (int i = 0; i < n; i++) {
            long target = downTime + t[i];
            long now = SystemClock.uptimeMillis();
            if (target > now) {
                SystemClock.sleep(target - now);
            }
            int action = i == 0 ? MotionEvent.ACTION_DOWN
                    : i == n - 1 ? MotionEvent.ACTION_UP : MotionEvent.ACTION_MOVE;
            if (!inject(downTime, SystemClock.uptimeMillis(), action, x[i], y[i])) {
                if (action != MotionEvent.ACTION_UP) {
                    // Never leave a finger stuck down.
                    inject(downTime, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, x[i], y[i]);
                }
                return "ERR inject rejected at point " + i;
            }
        }
        return "OK " + (SystemClock.uptimeMillis() - downTime);
    }

    private static boolean inject(long downTime, long eventTime, int action, float x, float y)
            throws Exception {
        MotionEvent.PointerProperties[] props = {new MotionEvent.PointerProperties()};
        props[0].id = 0;
        props[0].toolType = MotionEvent.TOOL_TYPE_FINGER;
        MotionEvent.PointerCoords[] coords = {new MotionEvent.PointerCoords()};
        coords[0].x = x;
        coords[0].y = y;
        coords[0].pressure = action == MotionEvent.ACTION_UP ? 0f : 1f;
        coords[0].size = 0.05f;
        coords[0].touchMajor = 12f;
        coords[0].touchMinor = 12f;
        MotionEvent ev = MotionEvent.obtain(downTime, eventTime, action, 1, props, coords,
                0, 0, 1f, 1f, touchDeviceId, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        try {
            Object ok = injectMethod.invoke(inputManager, ev, INJECT_MODE_ASYNC);
            return !(ok instanceof Boolean) || (Boolean) ok;
        } finally {
            ev.recycle();
        }
    }
}
