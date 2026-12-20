import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.HashMap;

public final class Hunin {
    private static final class Status {
        boolean many, complete;
        int retained;
        long dropped;
    }
    private final HashMap<String, Status> status = new HashMap<>();
    private final ArrayList<String> rows = new ArrayList<>();
    private int remaining = 960 * 1024;
    private boolean invalid, finished;
    public Hunin() {
        String declarations = System.getenv("HUNIN_RECORDS");
        if (declarations != null && !declarations.isEmpty()) {
            for (String line : declarations.split("\n")) {
                Status s = new Status();
                s.many = line.charAt(0) == '+';
                status.put(line.substring(1), s);
            }
        }
        origin = System.nanoTime();
    }

    private static void quote(StringBuilder out, String text) {
        int start = out.length();
        out.append('"');
        for (int i = 0; i < text.length(); i++) {
            if (out.length() - start > 65536)
                throw new IllegalArgumentException();
            char c = text.charAt(i);
            int shortCode = "\b\f\n\r\t".indexOf(c);
            if (shortCode >= 0)
                out.append('\\').append("bfnrt".charAt(shortCode));
            else if (c < 32)
                out.append(String.format("\\u%04x", (int)c));
            else if (c == '"' || c == '\\')
                out.append('\\').append(c);
            else if (Character.isHighSurrogate(c) && i + 1 < text.length() &&
                     Character.isLowSurrogate(text.charAt(i + 1)))
                out.append(c).append(text.charAt(++i));
            else if (Character.isSurrogate(c))
                throw new IllegalArgumentException();
            else
                out.append(c);
        }
        out.append('"');
    }

    private static void encode(StringBuilder out, Object value, int depth) {
        if (out.length() > 65536)
            throw new IllegalArgumentException();
        if (value == null || value instanceof Boolean || value instanceof Integer ||
            value instanceof Long || value instanceof Short || value instanceof Byte ||
            (value instanceof Double && Double.isFinite((Double)value)) ||
            (value instanceof Float && Float.isFinite((Float)value)))
            out.append(value);
        else if (value instanceof String)
            quote(out, (String)value);
        else if (depth <= 8 && value instanceof java.util.Map<?,?>) {
            out.append('{');
            var keys = new java.util.HashSet<String>();
            for (var entry : ((java.util.Map<?,?>)value).entrySet()) {
                if (!keys.isEmpty())
                    out.append(',');
                if (!(entry.getKey() instanceof String))
                    throw new IllegalArgumentException();
                String key = (String)entry.getKey();
                if (key.length() > 128 || !keys.add(key) || keys.size() > 256)
                    throw new IllegalArgumentException();
                quote(out, key);
                out.append(':');
                encode(out, entry.getValue(), depth + 1);
            }
            out.append('}');
        } else if (depth <= 8 && value instanceof java.util.List<?>) {
            out.append('[');
            boolean first = true;
            for (var item : (java.util.List<?>)value) {
                if (!first)
                    out.append(',');
                first = false;
                encode(out, item, depth + 1);
            }
            out.append(']');
        } else
            throw new IllegalArgumentException();
    }

    private boolean fail() {
        invalid = true;
        return false;
    }
    public boolean record(String name, java.util.Map<String, ?> payload) {
        if (finished || invalid)
            return false;
        var s = status.get(name);
        if (payload == null || s == null || s.complete || (!s.many && s.dropped != 0))
            return fail();
        try {
            var data = new StringBuilder();
            encode(data, payload, 1);
            if (data.toString().getBytes(java.nio.charset.StandardCharsets.UTF_8).length > 65536)
                return fail();
            var row = new StringBuilder("[");
            quote(row, name);
            String snapshot = row.append(',').append(data).append(']').toString();
            int size = snapshot.getBytes(java.nio.charset.StandardCharsets.UTF_8).length + 1;
            if (rows.size() == 256 || size > remaining) {
                s.dropped = Math.incrementExact(s.dropped);
                return false;
            }
            remaining -= size;
            rows.add(snapshot);
            s.retained++;
            s.complete = !s.many;
            return true;
        } catch (RuntimeException e) {
            return fail();
        }
    }

    public boolean complete(String name) {
        if (finished || invalid)
            return false;
        var s = status.get(name);
        if (s == null || !s.many || s.complete)
            return fail();
        s.complete = true;
        return true;
    }

    private void exportCustom(StringBuilder out) {
        if (invalid) {
            out.append(",\"custom\":null");
            return;
        }
        if (status.isEmpty())
            return;
        out.append(",\"custom\":{\"rows\":[")
            .append(String.join(",", rows))
            .append("],\"status\":{");
        boolean first = true;
        for (var entry : status.entrySet()) {
            if (!first)
                out.append(',');
            first = false;
            quote(out, entry.getKey());
            var s = entry.getValue();
            out.append(":{\"retained\":")
                .append(s.retained)
                .append(",\"dropped\":")
                .append(s.dropped)
                .append(",\"complete\":")
                .append(s.complete)
                .append('}');
        }
        out.append("}}");
    }

    private static final class Event {
        final String kind, name, unit;
        Number value;

        Event(String kind, String name, Number value, String unit) {
            this.kind = kind;
            this.name = name;
            this.value = value;
            this.unit = unit;
        }
    }

    private final ArrayList<Event> events = new ArrayList<>();
    private final HashMap<String, Event> counters = new HashMap<>();
    private long dropped;
    private final long origin;

    private void add(String kind, String name, Number value, String unit) {
        if (events.size() >= 1024) {
            dropped++;
            return;
        }
        events.add(new Event(kind, name, value, unit));
    }

    public void measure(String name, double value, String unit) {
        add("measure", name, value, unit);
    }

    public void mark(String name) { add("mark", name, System.nanoTime() - origin, "ns"); }

    public void span(String name, Runnable work) {
        long start = System.nanoTime();
        try {
            work.run();
        } finally {
            add("span", name, System.nanoTime() - start, "ns");
        }
    }

    public void counter(String name, long delta) {
        var entry = counters.get(name);
        if (entry != null) {
            entry.value = Math.addExact(entry.value.longValue(), delta);
        } else if (events.size() < 1024) {
            var first = new Event("counter", name, delta, "count");
            events.add(first);
            counters.put(name, first);
        } else
            dropped++;
    }

    private static String label(String text) {
        if (text.chars().anyMatch(c -> c < 32 || c == '"' || c == '\\'))
            throw new IllegalArgumentException("invalid label");
        return "\"" + text + "\"";
    }

    private static void gate(BufferedReader in, String label, String expected) throws Exception {
        System.out.println(label + " " + System.getenv("HUNIN_CONTROL_TOKEN"));
        System.out.flush();
        if (!expected.equals(in.readLine()))
            throw new IllegalStateException("invalid work gate");
    }

    public static void run(java.util.function.Predicate<Hunin> work) throws Exception {
        var in = new BufferedReader(new InputStreamReader(System.in));
        gate(in, "HUNIN_READY", "HUNIN_GO");
        var h = new Hunin();
        boolean output = work.test(h);
        long elapsed = System.nanoTime() - h.origin;
        h.finished = true;
        var buffer = new StringBuilder("{\"version\":1,\"duration_ns\":")
                         .append(elapsed)
                         .append(",\"dropped\":")
                         .append(h.dropped)
                         .append(",\"output\":")
                         .append(output)
                         .append(",\"events\":[");
        for (int i = 0; i < h.events.size(); i++) {
            var event = h.events.get(i);
            if (i > 0)
                buffer.append(',');
            buffer.append('[')
                .append(label(event.kind))
                .append(',')
                .append(label(event.name))
                .append(',')
                .append(event.value)
                .append(',')
                .append(label(event.unit))
                .append(']');
        }
        h.exportCustom(buffer.append(']'));
        Files.writeString(Path.of(System.getenv("HUNIN_SDK_REPORT")), buffer.append("}"),
                          StandardOpenOption.CREATE_NEW);
        gate(in, "HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
    }
}
