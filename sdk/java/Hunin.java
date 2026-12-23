import java.io.IOException;
import java.nio.file.*;

public final class Hunin {
    private static long sequence;

    public static synchronized void observe(String jsonMembers) throws IOException {
        String path = System.getenv("HUNIN_SDK");
        if (path == null) return;
        if (jsonMembers.contains("\n") || jsonMembers.contains("\r"))
            throw new IllegalArgumentException("Expected one-line encoded JSON members");
        String row = "{\"pid\":" + ProcessHandle.current().pid() + ",\"sequence\":" + (++sequence)
            + ",\"unix_ms\":" + System.currentTimeMillis() + "," + jsonMembers + "}\n";
        Files.writeString(Path.of(path), row, StandardOpenOption.APPEND);
    }
}
