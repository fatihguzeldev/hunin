mod jobs;
#[path = "../../app/tests/support/python.rs"]
mod python;
mod read;
mod sdk;
#[path = "../support/stdio.rs"]
mod stdio;

fn isolated(home: &std::path::Path) -> std::process::Command {
    let mut cmd = stdio::cli();
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("HUNIN_CONFIG");
    cmd
}

mod settings;
