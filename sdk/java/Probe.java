public class Probe {
    public static void main(String[] args) throws Exception {
        Hunin.observe("\"kind\":\"start\",\"name\":\"work\",\"operation\":\"work-1\"");
        int checksum = 7;
        for (int i = 0; i < 60; i++) checksum += i;
        Hunin.observe("\"kind\":\"end\",\"name\":\"work\",\"operation\":\"work-1\"");
        Hunin.observe("\"kind\":\"custom\",\"name\":\"batch\",\"value\":{\"items\":1},"
            + "\"fields\":{\"value.items\":{\"unit\":\"count\",\"meaning\":\"completed items\"}}");
        System.out.println(checksum);
        Hunin.observe("\"kind\":\"value\",\"name\":\"checksum\",\"unit\":\"count\",\"value\":" + checksum);
    }
}
