import java.io.IOException;
import java.nio.file.*;

public final class Hunin {
    private static final ThreadLocal<String> writer = ThreadLocal.withInitial(() -> java.util.UUID.randomUUID().toString());
    private static final ThreadLocal<long[]> sequence = ThreadLocal.withInitial(() -> new long[1]);

    @SuppressWarnings("deprecation") // getId() also works on JDKs before threadId() was added.
    public static synchronized void observe(String jsonMembers) throws IOException {
        String path = System.getenv("HUNIN_SDK");
        if (path == null) return;
        if (jsonMembers.contains("\n") || jsonMembers.contains("\r"))
            throw new IllegalArgumentException("Expected one-line encoded JSON members");
        String row = "{\"pid\":" + ProcessHandle.current().pid() + ",\"sequence\":" + (++sequence.get()[0])
            + ",\"producer\":\"" + writer.get() + "\",\"worker\":\"" + Thread.currentThread().getId() + "\""
            + ",\"clock\":\"System.nanoTime\",\"source_ns\":" + System.nanoTime()
            + ",\"unix_ms\":" + System.currentTimeMillis() + "," + jsonMembers + "}\n";
        Files.writeString(Path.of(path), row, StandardOpenOption.APPEND);
    }
}
