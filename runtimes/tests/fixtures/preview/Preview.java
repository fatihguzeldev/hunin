import java.util.Map;

public class Preview {
    public static void resize(int[] input, int[] output) {
        for (int i = 0; i < input.length; i++) {
            output[i] = ((input[i] * 3 + 7) ^ (i & 255)) & 255;
        }
    }

    public static Object run() {
        int[] input = new int[65536];
        int[] output = new int[input.length];
        for (int i = 0; i < input.length; i++) input[i] = i & 255;

        // keep the sampled method busy across many 10 ms jfr periods without allocating per pass.
        long start = System.nanoTime();
        int batches = 0;
        do {
            resize(input, output);
            batches++;
        } while (System.nanoTime() - start < 1_000_000_000L);
        return Map.of("width", 256, "height", 256, "batches", batches, "pixels", output);
    }
}
