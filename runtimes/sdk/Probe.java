public class Probe {
    public static void main(String[] args) throws Exception {
        Hunin.run(h -> {
            h.measure("image.bytes", 4096, "bytes");
            return true;
        });
    }
}
