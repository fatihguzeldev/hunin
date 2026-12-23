public class Probe {
    public static void main(String[] args) throws Exception {
        int checksum = 7;
        for (int i = 0; i < 60; i++) checksum += i;
        System.out.println(checksum);
        Hunin.observe("\"kind\":\"value\",\"name\":\"checksum\",\"unit\":\"count\",\"value\":" + checksum);
    }
}
