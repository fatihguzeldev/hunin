int checksum = 7;
for (int i = 0; i < 60; i++) checksum += i;
System.Console.WriteLine(checksum);
Hunin.Observe("value", "checksum", checksum, "count");
