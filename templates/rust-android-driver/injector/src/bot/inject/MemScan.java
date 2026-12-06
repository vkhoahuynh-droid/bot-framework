package bot.inject;

import java.io.BufferedOutputStream;
import java.io.BufferedReader;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.IOException;
import java.io.PrintStream;
import java.io.RandomAccessFile;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * Root-only, read-only heap scanner for decrypted JSON objects (the "data oracle").
 *
 * Usage (as root):
 *   CLASSPATH=/data/local/tmp/bot-inject.jar app_process / bot.inject.MemScan \
 *       PID PREFIX_HEX [CONTAINS_HEX|-] [MAX_OBJECT_BYTES]
 *
 * Scans the target's private anonymous rw-p mappings for balanced, printable-ASCII JSON
 * objects that start with PREFIX (must start with '{') and, if given, contain CONTAINS.
 * Prints each unique object on its own line, then "DONE objects=N scanned_mb=M ms=T".
 * Arguments are hex so they survive adb, su and host-shell quoting unchanged.
 * It only opens /proc/PID/mem for reading; it never writes to the target process.
 */
public final class MemScan {
    private static final int CHUNK = 4 << 20;

    private MemScan() {}

    public static void main(String[] args) throws Exception {
        if (args.length < 2) {
            System.out.println("ERR usage: MemScan <pid> <prefix_hex> [contains_hex|-] [max_bytes]");
            return;
        }
        String pid = args[0];
        byte[] prefix = hex(args[1]);
        byte[] contains = args.length > 2 && !args[2].equals("-") ? hex(args[2]) : null;
        int maxObject = args.length > 3 ? Integer.parseInt(args[3]) : 4096;
        if (!pid.matches("\\d+") || prefix.length == 0 || prefix[0] != '{' || maxObject < 16) {
            System.out.println("ERR bad arguments");
            return;
        }
        long started = System.currentTimeMillis();
        List<long[]> regions = new ArrayList<>();
        try (BufferedReader r = new BufferedReader(new FileReader("/proc/" + pid + "/maps"))) {
            String line;
            while ((line = r.readLine()) != null) {
                String[] p = line.trim().split("\\s+", 6);
                if (p.length < 5 || !p[1].equals("rw-p")) {
                    continue;
                }
                String path = p.length == 6 ? p[5] : "";
                if (path.startsWith("/") || path.startsWith("[stack")) {
                    continue; // file-backed mappings and thread stacks
                }
                String[] se = p[0].split("-");
                long s = Long.parseUnsignedLong(se[0], 16);
                long e = Long.parseUnsignedLong(se[1], 16);
                long size = e - s;
                if (size >= 64 * 1024 && size <= 512L * 1024 * 1024) {
                    regions.add(new long[] {s, e});
                }
            }
        }

        Set<String> found = new LinkedHashSet<>();
        long scanned = 0;
        byte[] buf = new byte[CHUNK + maxObject];
        try (RandomAccessFile mem = new RandomAccessFile("/proc/" + pid + "/mem", "r")) {
            for (long[] region : regions) {
                long pos = region[0];
                int carry = 0;
                while (pos < region[1]) {
                    int want = (int) Math.min(CHUNK, region[1] - pos);
                    int n = readAt(mem, pos, buf, carry, want);
                    pos += want;
                    if (n <= 0) {
                        carry = 0;
                        continue;
                    }
                    scanned += n;
                    int len = carry + n;
                    scan(buf, len, prefix, contains, maxObject, found);
                    if (pos < region[1]) {
                        // Objects cut at the chunk edge are rescanned with the next chunk.
                        carry = Math.min(maxObject, len);
                        System.arraycopy(buf, len - carry, buf, 0, carry);
                    } else {
                        carry = 0;
                    }
                }
            }
        }

        PrintStream out = new PrintStream(
                new BufferedOutputStream(new FileOutputStream(FileDescriptor.out), 1 << 16),
                false, "UTF-8");
        for (String s : found) {
            out.println(s);
        }
        out.println("DONE objects=" + found.size() + " scanned_mb=" + (scanned >> 20)
                + " ms=" + (System.currentTimeMillis() - started));
        out.flush();
    }

    private static byte[] hex(String s) {
        int n = s.length() / 2;
        byte[] out = new byte[n];
        for (int i = 0; i < n; i++) {
            out[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        }
        return out;
    }

    private static int readAt(RandomAccessFile mem, long pos, byte[] buf, int off, int len) {
        try {
            mem.seek(pos);
            int total = 0;
            while (total < len) {
                int r = mem.read(buf, off + total, len - total);
                if (r < 0) {
                    break;
                }
                total += r;
            }
            return total;
        } catch (IOException e) {
            return -1; // unreadable (guard/unmapped) pages
        }
    }

    private static void scan(byte[] buf, int len, byte[] prefix, byte[] contains, int maxObject,
            Set<String> found) {
        int limit = len - prefix.length;
        outer:
        for (int i = 0; i <= limit; i++) {
            for (int k = 0; k < prefix.length; k++) {
                if (buf[i + k] != prefix[k]) {
                    continue outer;
                }
            }
            int depth = 0;
            int end = -1;
            int max = Math.min(len, i + maxObject);
            for (int j = i; j < max; j++) {
                byte b = buf[j];
                if (b < 0x20 || b > 0x7e) {
                    continue outer; // not a clean ASCII JSON object
                }
                if (b == '{') {
                    depth++;
                } else if (b == '}' && --depth == 0) {
                    end = j + 1;
                    break;
                }
            }
            if (end < 0 || (contains != null && indexOf(buf, i, end, contains) < 0)) {
                continue;
            }
            found.add(new String(buf, i, end - i, StandardCharsets.US_ASCII));
            i = end - 1;
        }
    }

    private static int indexOf(byte[] buf, int from, int to, byte[] pat) {
        outer:
        for (int i = from; i <= to - pat.length; i++) {
            for (int k = 0; k < pat.length; k++) {
                if (buf[i + k] != pat[k]) {
                    continue outer;
                }
            }
            return i;
        }
        return -1;
    }
}
