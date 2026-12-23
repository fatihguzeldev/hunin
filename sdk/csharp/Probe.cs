Hunin.Observe("start", "work", null, operation: "work-1");
int checksum = 7;
for (int i = 0; i < 60; i++) checksum += i;
Hunin.Observe("end", "work", null, operation: "work-1");
Hunin.Observe("custom", "batch", new { items = 1 }, fields: new System.Collections.Generic.Dictionary<string,object>{
    ["value.items"] = new { unit = "count", meaning = "completed items" }
});
System.Console.WriteLine(checksum);
Hunin.Observe("value", "checksum", checksum, "count");
