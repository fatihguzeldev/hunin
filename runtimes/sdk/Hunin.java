import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.HashMap;

public final class Hunin {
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
    private final long origin = System.nanoTime();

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
        Files.writeString(Path.of(System.getenv("HUNIN_SDK_REPORT")), buffer.append("]}"),
                          StandardOpenOption.CREATE_NEW);
        gate(in, "HUNIN_WORK_COMPLETE", "HUNIN_EXIT");
    }
}
