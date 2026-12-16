//! Test executable compiled once per lifecycle suite, including on Windows.
use std::{
    io::{self, BufRead, Read, Write},
    time::Duration,
};
fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let audio = exe.file_stem().unwrap() == "CaptionFlowAudio";
    let mode = std::fs::read_to_string(dir.join("scenario")).unwrap();
    let pid = if audio { "audio.pid" } else { "worker.pid" };
    std::fs::write(dir.join(pid), std::process::id().to_string()).unwrap();
    if audio {
        let mut out = io::stdout().lock();
        if mode == "truncated" {
            out.write_all(&[0; 6401]).unwrap();
            return;
        }
        for _ in 0..if mode == "blocked" { 10000 } else { 2 } {
            if out.write_all(&[0; 6400]).is_err() {
                return;
            }
        }
        if mode.starts_with("cycle") {
            out.flush().unwrap();
            std::thread::sleep(Duration::from_secs(30));
        }
        return;
    }
    let mut input = io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    assert!(line.contains("configure"));
    if mode == "error" {
        println!(r#"{{"type":"error","message":"Startup failed"}}"#);
    } else if mode == "no-ack" {
        println!(r#"{{"type":"ready","session_id":"fixture","sequence":1,"elapsed_ms":1}}"#);
    } else if mode != "silent" {
        println!(r#"{{"type":"ready"}}"#);
    }
    if matches!(mode.as_str(), "silent" | "error" | "blocked") {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    loop {
        let mut tag = [0; 1];
        input.read_exact(&mut tag).unwrap();
        if tag[0] != 0 {
            line.clear();
            input.read_line(&mut line).unwrap();
            assert!(line.contains("stop"));
            break;
        }
        let mut len = [0; 4];
        input.read_exact(&mut len).unwrap();
        assert_eq!(u32::from_le_bytes(len), 6400);
        input.read_exact(&mut [0; 6400]).unwrap();
    }
    if mode == "no-ack" {
        return;
    }
    println!(r#"{{"type":"source","caption_id":"0","revision":1,"text":"{mode}","final":true}}"#);
}
