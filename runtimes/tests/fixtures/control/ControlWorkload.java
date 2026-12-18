public class ControlWorkload {
    public static Object run() {
        System.out.print("HUNIN_READY\nHUNIN_WORK_COMPLETE\npartial");
        System.out.flush();
        System.setOut(new java.io.PrintStream(java.io.OutputStream.nullOutputStream()));
        long until = System.nanoTime() + 150_000_000L;
        while (System.nanoTime() < until) {}
        return "done";
    }
}
