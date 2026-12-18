//! the fixture is deliberately literal. no project behavior is inferred.
pub(super) fn records(language: &str, runtime: &str) -> String {
    let snippet = match language {
        "javascript" | "typescript" | "browser" => {
            r#"export function run(h) {
  h.record("cache_retention", {
    runtime: "RUNTIME",
    trials: [{cleared: [], released: false}, {cleared: ["images"], released: true}],
    minimal_clear_sets: [["images"]]
  })
  h.record("cache_release", {cache: "images", bytes: 4096})
  h.record("cache_release", {cache: "fonts", bytes: 2048})
  h.complete("cache_release")
  return {ok: true}
}
"#
        }
        "python" => {
            r#"def run(h):
    h.record("cache_retention", {
        "runtime": "RUNTIME",
        "trials": [{"cleared": [], "released": False}, {"cleared": ["images"], "released": True}],
        "minimal_clear_sets": [["images"]]
    })
    h.record("cache_release", {"cache": "images", "bytes": 4096})
    h.record("cache_release", {"cache": "fonts", "bytes": 2048})
    h.complete("cache_release")
    return {"ok": True}
"#
        }
        "ruby" => {
            r#"def run(h)
  h.record("cache_retention", {
    "runtime" => "RUNTIME",
    "trials" => [{"cleared" => [], "released" => false}, {"cleared" => ["images"], "released" => true}],
    "minimal_clear_sets" => [["images"]]
  })
  h.record("cache_release", {"cache" => "images", "bytes" => 4096})
  h.record("cache_release", {"cache" => "fonts", "bytes" => 2048})
  h.complete("cache_release")
  true
end
"#
        }
        "php" => {
            r#"<?php
function run(Hunin $h): bool {
    $h->record("cache_retention", [
        "runtime" => "RUNTIME",
        "trials" => [["cleared"=>[], "released"=>false], ["cleared"=>["images"], "released"=>true]],
        "minimal_clear_sets" => [["images"]]
    ]);
    $h->record("cache_release", ["cache"=>"images", "bytes"=>4096]);
    $h->record("cache_release", ["cache"=>"fonts", "bytes"=>2048]);
    $h->complete("cache_release");
    return true;
}
"#
        }
        "go" => {
            r#"package main

func run(h *Hunin) any {
    h.Record("cache_retention", map[string]any{
        "runtime": "RUNTIME",
        "trials": []any{
            map[string]any{"cleared": []any{}, "released": false},
            map[string]any{"cleared": []any{"images"}, "released": true},
        },
        "minimal_clear_sets": []any{[]any{"images"}},
    })
    h.Record("cache_release", map[string]any{"cache":"images", "bytes":uint64(4096)})
    h.Record("cache_release", map[string]any{"cache":"fonts", "bytes":uint64(2048)})
    h.Complete("cache_release")
    return true
}
"#
        }
        "rust" => {
            r#"pub mod hunin;
use hunin::{array, object};

fn main() -> std::io::Result<()> {
    hunin::run(|h| {
        h.record("cache_retention", object([
            ("runtime", "RUNTIME".into()),
            ("trials", array([
                object([("cleared", array([])), ("released", false.into())]),
                object([("cleared", array(["images".into()])), ("released", true.into())]),
            ])),
            ("minimal_clear_sets", array([array(["images".into()])])),
        ]));
        h.record("cache_release", object([("cache", "images".into()), ("bytes", 4096_u64.into())]));
        h.record("cache_release", object([("cache", "fonts".into()), ("bytes", 2048_u64.into())]));
        h.complete("cache_release");
        true
    })
}
"#
        }
        "java" => {
            r#"import java.util.List;
import java.util.Map;

public class Probe {
    public static void main(String[] args) throws Exception {
        Hunin.run(h -> {
            h.record("cache_retention", Map.of(
                "runtime", "RUNTIME",
                "trials", List.of(
                    Map.of("cleared", List.of(), "released", false),
                    Map.of("cleared", List.of("images"), "released", true)),
                "minimal_clear_sets", List.of(List.of("images"))));
            h.record("cache_release", Map.of("cache", "images", "bytes", 4096L));
            h.record("cache_release", Map.of("cache", "fonts", "bytes", 2048L));
            h.complete("cache_release");
            return true;
        });
    }
}
"#
        }
        "csharp" => {
            r#"using Row = System.Collections.Generic.Dictionary<string, object>;

Hunin.Run(h => {
    h.Record("cache_retention", new Row {
        ["runtime"] = "RUNTIME",
        ["trials"] = new Row[] {
            new Row { ["cleared"] = new string[] {}, ["released"] = false },
            new Row { ["cleared"] = new string[] {"images"}, ["released"] = true }
        },
        ["minimal_clear_sets"] = new string[][] {new string[] {"images"}}
    });
    h.Record("cache_release", new Row { ["cache"] = "images", ["bytes"] = 4096UL });
    h.Record("cache_release", new Row { ["cache"] = "fonts", ["bytes"] = 2048UL });
    h.Complete("cache_release");
    return true;
});
"#
        }
        "c" | "cpp" => {
            r#"#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#endif
#include "hunin.h"

static int run(hunin *h) {
    hunin_value names[] = {hunin_string("images")};
    hunin_value sets[] = {hunin_array(names, 1)};
    hunin_field before[] = {{"cleared", hunin_array(NULL, 0)}, {"released", hunin_boolean(0)}};
    hunin_field after[] = {{"cleared", sets[0]}, {"released", hunin_boolean(1)}};
    hunin_value trials[] = {hunin_object(before, 2), hunin_object(after, 2)};
    hunin_field report[] = {{"runtime", hunin_string("RUNTIME")},
                            {"trials", hunin_array(trials, 2)},
                            {"minimal_clear_sets", hunin_array(sets, 1)}};
    hunin_record(h, "cache_retention", hunin_object(report, 3));
    hunin_field images[] = {{"cache", names[0]}, {"bytes", hunin_unsigned(4096)}};
    hunin_field fonts[] = {{"cache", hunin_string("fonts")}, {"bytes", hunin_unsigned(2048)}};
    hunin_record(h, "cache_release", hunin_object(images, 2));
    hunin_record(h, "cache_release", hunin_object(fonts, 2));
    hunin_complete(h, "cache_release");
    return 1;
}

int main(void) { return hunin_run(run); }
"#
        }
        _ => unreachable!("validated SDK language"),
    };
    let example = snippet.replace("RUNTIME", runtime);
    if language == "typescript" {
        format!(
            "import type {{ Hunin }} from \"./hunin.mjs\"\n\n{}",
            example.replace("run(h)", "run(h: Hunin)")
        )
    } else {
        example
    }
}
