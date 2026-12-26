// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in for the GitHub CLI, compiled by the tests into their own
//! directory. It records each call in `calls.log` beside itself and never
//! talks to anyone. A `fail` file beside it makes every call fail. A
//! `hang-list` or `hang-create` file makes that call write `started-list` or
//! `started-create` and sleep in this process (with no child processes) so
//! cancel and timeout tests can kill it cleanly.

use std::io::{Read, Write};

fn main() {
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut body = String::new();
    if args.iter().any(|arg| arg == "--body-file") {
        std::io::stdin().read_to_string(&mut body).unwrap();
    }
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("calls.log")).unwrap();
    writeln!(log, "{}", args.join(" ")).unwrap();
    if !body.is_empty() {
        std::fs::write(dir.join("body.md"), body).unwrap();
    }
    if dir.join("fail").exists() {
        eprintln!("stand-in refused");
        std::process::exit(1);
    }
    let verb = (args.first().map(String::as_str), args.get(1).map(String::as_str));
    if matches!(verb, (Some("issue"), Some("list"))) && dir.join("hang-list").exists() {
        std::fs::write(dir.join("started-list"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    if matches!(verb, (Some("issue" | "pr"), Some("create"))) && dir.join("hang-create").exists() {
        std::fs::write(dir.join("started-create"), "").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    match verb {
        (Some("issue"), Some("list")) => println!("[]"),
        (Some("issue"), Some("create")) => println!("https://github.com/acme/widgets/issues/7"),
        (Some("pr"), Some("create")) => println!("https://github.com/acme/widgets/pull/8"),
        _ => std::process::exit(2),
    }
}
