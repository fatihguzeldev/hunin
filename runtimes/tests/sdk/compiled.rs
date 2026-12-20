mod context;
use super::*;

#[test]
#[ignore = "requires go"]
fn go() {
    check(
        "go",
        "",
        Runtime::Executable,
        "probe.go",
        r#"package main
import ("strings";"os";"strconv";"math")
func run(h *Hunin) any {
    mode:=os.Getenv("SDK_CASE")
    if strings.Contains(mode,",") {
        for _,s:=range strings.Split(mode,",") {
            n,_:=strconv.Atoi(s)
            h.Record("many",map[string]any{"i":strings.Repeat("é",n/2)+strings.Repeat("a",n%2)})
        }
        h.Complete("many")
        return true
    }
    x:=[]any{"original"}
    h.Record("many",map[string]any{"i":uint64(0)})
    h.Record("one",map[string]any{"x":x})
    x[0]="mutated"
    limit:=256
    switch mode {
    case "missing":return h.Complete("empty")
    case "duplicate":return !h.Record("one",map[string]any{"x":x})
    case "late":return h.Complete("many") && !h.Record("many",map[string]any{"i":1})
    case "invalid":return !h.Record("many",map[string]any{"i":math.NaN()})
    case "full":limit=255
    }
    for i:=1;i<limit;i++ { if h.Record("many",map[string]any{"i":i})!=(i<255){return false} }
    return h.Complete("many") && h.Complete("empty")
}"#,
        &["go", "build", "-o", PROBE, "probe.go", "hunin.go"],
        PROBE,
    );
}

#[test]
#[ignore = "requires rustc"]
fn rust() {
    check(
        "rust",
        "",
        Runtime::Executable,
        "probe.rs",
        r#"pub mod hunin;
fn main() -> std::io::Result<()> {
    hunin::run(|h|{
        let mode=std::env::var("SDK_CASE").unwrap();
        if mode.contains(',') {
            for n in mode.split(','){
                let n=n.parse::<usize>().unwrap();
                let text="é".repeat(n/2)+&"a".repeat(n%2);
                h.record("many",hunin::object([("i",text.into())]));
            }
            h.complete("many");
            return true;
        }
        let mut x=String::from("original");
        h.record("many",hunin::object([("i",0_u64.into())]));
        h.record("one",hunin::object([("x",hunin::array([x.as_str().into()]))]));
        x.clear();
        let limit=match mode.as_str() {
            "missing"=>return h.complete("empty"),
            "duplicate"=>return !h.record("one",hunin::object([("x",hunin::array([x.into()]))])),
            "late"=>return h.complete("many") && !h.record("many",hunin::object([("i",1_u64.into())])),
            "invalid"=>return !h.record("many",hunin::object([("i",f64::NAN.into())])),
            "full"=>255_u64,
            _=>256,
        };
        for i in 1..limit {
            if h.record("many",hunin::object([("i",i.into())]))!=(i<255){return false}
        }
        h.complete("many") && h.complete("empty")
    })
}"#,
        &["rustc", "--edition=2024", "-Dwarnings", "probe.rs"],
        PROBE,
    );
}

#[test]
#[ignore = "requires cc and c++"]
fn c_and_cpp() {
    for (language, compiler, file) in [("c", "cc", "probe.c"), ("cpp", "c++", "probe.cpp")] {
        check(
            language,
            "",
            Runtime::Executable,
            file,
            r#"
#define _POSIX_C_SOURCE 200809L
#include "hunin.h"
int run(hunin *h){
    const char *mode=getenv("SDK_CASE");
    if(strchr(mode,',')){
        char data[65530];
        while(*mode){
            char *end;
            long n=strtol(mode,&end,10);
            if(n<1 || n>=65530)return 0;
            for(long i=0;i+1<n;i+=2){data[i]=(char)0xc3;data[i+1]=(char)0xa9;}
            if(n%2)data[n-1]='a';
            data[n]=0;
            hunin_field row[]={{"i",hunin_string(data)}};
            hunin_record(h,"many",hunin_object(row,1));
            mode=*end?end+1:end;
        }
        hunin_complete(h,"many");
        return 1;
    }
    char x[]="original";
    hunin_value a[]={hunin_string(x)};
    hunin_field one[]={{"x",hunin_array(a,1)}};
    for(int i=0;i<(strcmp(mode,"full")?256:255);i++){
        hunin_field row[]={{"i",hunin_unsigned(i)}};
        if(hunin_record(h,"many",hunin_object(row,1))!=(i<255))return 0;
        if(!i){
            hunin_record(h,"one",hunin_object(one,1));x[0]='!';
            if(!strcmp(mode,"missing"))return hunin_complete(h,"empty");
            if(!strcmp(mode,"duplicate"))return !hunin_record(h,"one",hunin_object(one,1));
            if(!strcmp(mode,"late"))return hunin_complete(h,"many") && !hunin_record(h,"many",hunin_object(row,1));
            if(!strcmp(mode,"invalid")){
                row[0].value=hunin_float(NAN);
                return !hunin_record(h,"many",hunin_object(row,1));
            }
        }
    }
    return hunin_complete(h,"many") && hunin_complete(h,"empty");
}
int main(void){return hunin_run(run);}
"#,
            &[compiler, "-Wall", "-Werror", file, "-o", PROBE],
            PROBE,
        );
    }
}

#[test]
#[ignore = "requires javac and java"]
fn java() {
    check(
        "java",
        "java",
        Runtime::Java,
        "Probe.java",
        r#"
import java.util.*;
public class Probe {
    public static void main(String[] args) throws Exception {
        Hunin.run(h -> {
            var mode=System.getenv("SDK_CASE");
            if (mode.contains(",")){
                for(String part:mode.split(",")){
                    int n=Integer.parseInt(part);
                    h.record("many",Map.of("i","\u00e9".repeat(n/2)+"a".repeat(n%2)));
                }
                h.complete("many");
                return true;
            }
            var x=new ArrayList<>(List.of("original"));
            h.record("many",Map.of("i",0L));
            h.record("one",Map.of("x",x));
            x.clear();
            if(mode.equals("missing"))return h.complete("empty");
            if(mode.equals("duplicate"))return !h.record("one",Map.of("x",x));
            if(mode.equals("late"))return h.complete("many") && !h.record("many",Map.of("i",1));
            if(mode.equals("invalid"))return !h.record("many",Map.of("i",Double.NaN));
            for(int i=1;i<(mode.equals("full")?255:256);i++) if(h.record("many",Map.of("i",i))!=(i<255))return false;
            return h.complete("many") && h.complete("empty");
        });
    }
}"#,
        &["javac", "Probe.java", "Hunin.java"],
        "Probe.class",
    );
}

#[test]
#[ignore = "requires dotnet 10"]
fn csharp() {
    check(
        "csharp",
        "dotnet",
        Runtime::Dotnet,
        "Probe.cs",
        r#"
using System.Collections.Generic;
Hunin.Run(h => {
    var mode=System.Environment.GetEnvironmentVariable("SDK_CASE");
    if (mode.Contains(",")){
        foreach(string part in mode.Split(',')){
            int n=int.Parse(part);
            h.Record("many",new Dictionary<string,object>{{"i",new string('é',n/2)+new string('a',n%2)}});
        }
        h.Complete("many");
        return true;
    }
    var x = new List<string>{"original"};
    h.Record("many",new Dictionary<string,object>{{"i",0UL}});
    h.Record("one",new Dictionary<string,object>{{"x",x}});
    x.Clear();
    if(mode=="missing")return h.Complete("empty");
    if(mode=="duplicate")return !h.Record("one",new Dictionary<string,object>{{"x",x}});
    if(mode=="late")return h.Complete("many") && !h.Record("many",new Dictionary<string,object>{{"i",1}});
    if(mode=="invalid")return !h.Record("many",new Dictionary<string,object>{{"i",double.NaN}});
    for(int i=1;i<(mode=="full"?255:256);i++) if(h.Record("many",new Dictionary<string,object>{{"i",i}})!=(i<255))return false;
    return h.Complete("many") && h.Complete("empty");
});"#,
        &[
            "dotnet",
            "build",
            "Probe.csproj",
            "-o",
            "result",
            "--disable-build-servers",
            "-p:NuGetAudit=false",
        ],
        "result/Probe.dll",
    );
}
