//! The test binary doubles as the child process via fixture_worker.
use serde_json::Value;
use std::{
    env, fs,
    path::PathBuf,
    process::{self, Command},
    thread,
    time::Duration,
};
use tempfile::{TempDir, tempdir};

// CI can point the same tests at the executable extracted from a release package.
fn potato() -> Command {
    Command::new(
        env::var_os("POTATO_TEST_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_potato").into()),
    )
}

fn exec(d: &TempDir, args: &[&str], expected: i32) -> Value {
    let out = potato()
        .current_dir(d.path())
        .arg("--json")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(expected),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn shell(d: &TempDir, args: &[&str], windows: &str, linux: &str) {
    let mut args = args.to_vec();
    if cfg!(windows) {
        args.extend(["--", "cmd.exe", "/d", "/c", windows]);
    } else {
        args.extend(["--", "sh", "-c", linux]);
    }
    exec(d, &args, 0);
}

const MAX_MIB: u32 = if cfg!(target_pointer_width = "32") {
    4095
} else {
    65_536
};

#[test]
fn validates_job_limits_before_launching_a_command() {
    let d = tempdir().unwrap();
    let bad = exec(
        &d,
        &[
            "init",
            "--ceiling-mib",
            &(MAX_MIB + 1).to_string(),
            "--",
            "cmd.exe",
        ],
        2,
    );
    assert!(
        bad["error"]
            .as_str()
            .unwrap()
            .contains(&MAX_MIB.to_string())
    );
    assert!(!d.path().join("potato.toml").exists());
    let ok = exec(
        &d,
        &[
            "init",
            "--ceiling-mib",
            &MAX_MIB.to_string(),
            "--",
            "cmd.exe",
        ],
        0,
    );
    assert_eq!(ok["ceiling_mib"], MAX_MIB);
}

fn suite(mode: &str, extra: &str) -> TempDir {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("fixture"), "expected value").unwrap();
    fs::write(dir.path().join("implementation"), "expected value").unwrap();
    let exe = env::current_exe().unwrap();
    fs::write(
        dir.path().join("potato.toml"),
        format!(
            r#"
        ceiling_mib=256
        repeat=1
        timeout_ms=5000
        freeze=["fixture"]
        [[workload]]
        name="Check <output>"
        command=['{}','--exact','fixture_worker','--nocapture']
        env={{POTATO_TEST_MODE='{mode}'}}
        {extra}
    "#,
            exe.display()
        ),
    )
    .unwrap();
    dir
}

#[test]
fn fixture_worker() {
    let Ok(mode) = env::var("POTATO_TEST_MODE") else {
        return;
    };
    let dir = PathBuf::from(env::var_os("POTATO_OUT").unwrap());
    match mode.as_str() {
        "outside-parent" => {
            let status = Command::new(env::current_exe().unwrap())
                .args(["--exact", "fixture_worker", "--nocapture"])
                .env("POTATO_TEST_MODE", "outside-worker")
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }
        "outside-worker" => {
            let dest = PathBuf::from(fs::read_to_string("destination").unwrap());
            let value = fs::read_to_string("implementation").unwrap();
            if !value.is_empty() {
                fs::write(dest.join("receipt.txt"), value).unwrap();
                fs::write(dest.join(format!("export-{}.dat", process::id())), b"ok").unwrap();
                fs::write(dest.join("scratch.tmp"), b"discard").unwrap();
                fs::remove_file(dest.join("scratch.tmp")).unwrap();
                fs::write(dest.join("stage.tmp"), b"final").unwrap();
                fs::rename(dest.join("stage.tmp"), dest.join("final.csv")).unwrap();
            }
            thread::sleep(Duration::from_millis(28));
        }
        "change-input" => {
            if let Ok(target) = fs::read_to_string("mutate") {
                if target == "fixture" {
                    fs::write(target, "changed").unwrap();
                } else {
                    let toml = fs::read_to_string("potato.toml").unwrap();
                    fs::write("potato.toml", toml.replace("repeat=1", "repeat=2")).unwrap();
                }
            }
            println!("ok");
        }
        "leave-child" => {
            // Exercise a launcher exiting while its worker still owns both pipes.
            let child = Command::new(env::current_exe().unwrap())
                .args(["--exact", "fixture_worker"])
                .env("POTATO_TEST_MODE", "hold")
                .spawn()
                .unwrap();
            fs::write("worker.pid", child.id().to_string()).unwrap();
            drop(child);
        }
        "products" => {
            fs::copy("implementation", dir.join("export.bin")).unwrap();
        }
        "export" => {
            fs::create_dir(dir.join("nested")).unwrap();
            let bytes = fs::read("implementation").unwrap();
            if !bytes.is_empty() {
                fs::write(dir.join("nested/result.any"), bytes).unwrap();
            }
            println!("Done");
        }
        "structured" => {
            let value = fs::read_to_string("implementation").unwrap();
            fs::write(
                dir.join("data.any"),
                serde_json::to_vec(&serde_json::json!({"nonce":process::id(),"nested":[value]}))
                    .unwrap(),
            )
            .unwrap();
        }
        #[cfg(windows)]
        "pipe-input" => {
            let input = env::var("POTATO_DISK_INPUT").unwrap();
            assert_eq!(fs::read(input).unwrap(), fs::read("fixture").unwrap());
            fs::write(dir.join("ok"), "read").unwrap();
        }
        "disk" => {
            use std::{
                io::{Read, Write},
                net::TcpStream,
            };
            let url = env::var("POTATO_DISK_URL").unwrap();
            let (addr, path) = url
                .strip_prefix("http://")
                .unwrap()
                .split_once('/')
                .unwrap();
            let request = |method: &str, file: &str, body: &str| {
                let mut stream = TcpStream::connect(addr).unwrap();
                let payload = format!(
                    "{method} /{path}/{file} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(payload.as_bytes()).unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).unwrap();
                response
            };
            assert!(request("GET", "input", "").ends_with("expected value"));
            assert!(request("PUT", "report", "payload").is_empty());
            assert!(request("PUT", "report", "payload").starts_with("HTTP/1.1 201"));
            assert!(request("GET", "report", "").ends_with("payload"));
            assert!(request("PUT", "huge", &"x".repeat(1024)).starts_with("HTTP/1.1 507"));
            assert!(request("GET", "../secret", "").starts_with("HTTP/1.1 404"));
        }
        "grow" => {
            let grow = fs::read_to_string("implementation").unwrap() == "grow";
            thread::sleep(Duration::from_millis(90));
            let buf = vec![7u8; if grow { 16 << 20 } else { 1024 }];
            thread::sleep(Duration::from_millis(100));
            std::hint::black_box(&buf);
            fs::write(dir.join("result"), "identical").unwrap();
        }
        "vary-content" => {
            let mut bytes = vec![0u8; 256];
            bytes[128..132].copy_from_slice(&process::id().to_be_bytes());
            match fs::read_to_string("implementation").unwrap().as_str() {
                "short" => bytes.truncate(120),
                "changed" => bytes[253] = 99,
                _ => {}
            }
            fs::write(dir.join("result"), bytes).unwrap();
        }
        "renamed" => {
            fs::write(
                dir.join(format!("export-{}", process::id())),
                fs::read("implementation").unwrap(),
            )
            .unwrap();
        }
        "get-fixture" => {
            use std::{
                io::{Read, Write},
                net::TcpStream,
            };
            let url = env::var("POTATO_URL").unwrap();
            let (address, key) = url
                .strip_prefix("http://")
                .unwrap()
                .split_once('/')
                .unwrap();
            for expected in [16, 1024] {
                let mut socket = TcpStream::connect(address).unwrap();
                write!(socket, "GET /{key} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
                let mut buf = Vec::new();
                socket.read_to_end(&mut buf).unwrap();
                let offset = buf.windows(4).position(|b| b == b"\r\n\r\n").unwrap() + 4;
                assert_eq!(buf[offset..], vec![7; expected]);
                if expected == 1024 {
                    fs::write(dir.join("out"), &buf[offset..]).unwrap();
                }
            }
        }
        "read-paced" => {
            use std::io::Read;
            let mut bytes = vec![];
            std::io::stdin().read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes.len(), 1024);
            fs::write(dir.join("out"), bytes).unwrap();
        }
        "vary" => {
            if !fs::read("implementation").unwrap().is_empty() {
                fs::write(dir.join("vary"), process::id().to_string()).unwrap();
            }
        }
        "random" => println!("PID {}", process::id()),
        #[cfg(target_os = "linux")]
        "limits" => linux::check_limits(),
        "memory" => {
            let mut buf = Vec::<u8>::new();
            if buf.try_reserve_exact(40 << 20).is_err() {
                process::exit(12);
            }
            buf.resize(40 << 20, 17);
            std::hint::black_box(&buf);
            thread::sleep(Duration::from_millis(85));
        }
        "hold" => {
            thread::sleep(Duration::from_secs(10));
        }
        "spawn" => {
            let mut c = Command::new(env::current_exe().unwrap())
                .args(["--exact", "fixture_worker"])
                .env("POTATO_TEST_MODE", "memory")
                .spawn()
                .unwrap();
            let status = c.wait().unwrap();
            if !status.success() {
                process::exit(41);
            }
        }
        #[cfg(windows)]
        "check" => gui_fixture::window(&dir),
        "overflow" => {
            use std::io::Write;
            let _ = std::io::stdout().write_all(&vec![42; 9 << 20]);
        }
        _ => panic!("Unknown fixture"),
    }
}
#[test]
fn catches_a_successful_process_returning_the_wrong_file() {
    let d = suite("products", "outputs=['export.bin']\nstdout='ignore'");
    exec(&d, &["baseline"], 0);
    let ok = exec(&d, &["test", "--memory", "128", "--cpu", "25"], 0);
    assert_eq!(ok["output_checked"], true);
    assert_eq!(ok["current"]["cases"][0]["runs"][0]["exit"], 0);
    let html = fs::read_to_string(d.path().join(".potato/report.html")).unwrap();
    assert!(html.contains("Check &lt;output&gt;"));
    assert!(html.contains("Lowest passing limit"));
    assert!(html.contains("<th>Change</th>"));
    fs::write(d.path().join("implementation"), "incorrect data").unwrap();
    let bad = exec(&d, &["test", "--memory", "128"], 1);
    assert_eq!(bad["passed"], false);
    assert_eq!(bad["current"]["cases"][0]["runs"][0]["exit"], 0);
    assert!(
        bad["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("differ")
    );
    assert!(bad["profiles"].as_array().unwrap().is_empty());
    let html = fs::read_to_string(d.path().join(".potato/report.html")).unwrap();
    assert!(html.contains("Control failed"));
    assert!(html.contains("Output files differ"));
    assert!(!html.contains("<h2>Performance</h2>"));
    assert!(
        fs::read_to_string(d.path().join(".potato/badge.svg"))
            .unwrap()
            .contains("failed")
    );
}
#[test]
fn rebuilds_old_reports_without_running_the_suite() {
    let d = suite("products", "outputs=['export.bin']\nstdout='ignore'");
    let mut saved = exec(&d, &["test", "--memory", "128"], 0);
    saved.as_object_mut().unwrap().remove("same_control");
    saved["workload_hash"] = "short".into();
    let mut failed = saved["profiles"][0].clone();
    failed["budget"]["memory_mib"] = 32.into();
    failed["cases"][0]["runs"][0]["problem"] = "<script>error</script>".into();
    saved["profiles"].as_array_mut().unwrap().push(failed);
    let bytes = serde_json::to_vec(&saved).unwrap();
    let file = d.path().join(".potato/report.json");
    fs::write(&file, &bytes).unwrap();
    fs::write(d.path().join("potato.toml"), "invalid").unwrap();

    let output = exec(&d, &["report"], 0);
    let html = fs::read_to_string(d.path().join(output["html"].as_str().unwrap())).unwrap();
    assert_eq!(fs::read(file).unwrap(), bytes);
    assert!(html.contains("1/2 passed"));
    assert!(html.contains("128 MiB"));
    assert!(!html.contains("<th>Change</th>"));
    assert!(html.contains("&lt;script&gt;error&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("data:font/woff2;base64,"));
    assert!(!html.contains("{{GEIST}}"));
    let logo = include_str!("../assets/potato.svg");
    assert!(html.contains(logo));
    let badge = fs::read_to_string(d.path().join(".potato/badge.svg")).unwrap();
    assert!(badge.contains(logo));

    let other = d.path().join("other.html");
    fs::write(&other, "keep me").unwrap();
    fs::write(d.path().join("other.json"), bytes).unwrap();
    exec(&d, &["report", "other.json"], 2);
    assert_eq!(fs::read_to_string(other).unwrap(), "keep me");
}

#[test]
fn automatic_files_survive_changes_to_the_program_but_not_the_result() {
    let d = suite("export", "stdout='ignore'\ncontains=['Done']");
    let base = exec(&d, &["baseline", "--memory", "64,32", "--cpu", "50"], 0);
    assert_eq!(
        base["reference"]["cases"][0]["outputs"]["exact"][0],
        "nested/result.any"
    );
    let ok = exec(&d, &["test", "--memory", "64", "--cpu", "50"], 0);
    assert_eq!(ok["previous_profiles"].as_array().unwrap().len(), 1);
    assert_eq!(ok["previous_profiles"][0]["budget"]["memory_mib"], 64);
    assert_eq!(ok["current"]["cases"][0]["warmups"], 1);
    assert_eq!(ok["timing"], "inconclusive");
    for data in ["different", ""] {
        fs::write(d.path().join("implementation"), data).unwrap();
        let v = exec(&d, &["test", "--memory", "64", "--cpu", "50"], 1);
        assert!(
            v["current"]["cases"][0]["runs"][0]["problem"]
                .as_str()
                .unwrap()
                .contains("nested/result.any"),
            "Unexpected failure: {}",
            v["current"]["cases"][0]
        );
    }
    assert_eq!(exec(&d, &["history"], 0).as_array().unwrap().len(), 3);
}

#[test]
fn preserves_declared_checks_on_legacy_baselines() {
    let d = suite("products", "outputs=['export.bin']\nstdout='ignore'");
    let mut v = exec(&d, &["baseline", "--memory", "128"], 0);
    v["schema"] = 1.into();
    v.as_object_mut().unwrap().remove("profiles");
    v["reference"]["cases"][0]
        .as_object_mut()
        .unwrap()
        .remove("outputs");
    fs::write(d.path().join(".potato/baseline.json"), v.to_string()).unwrap();
    let ok = exec(&d, &["test", "--memory", "128"], 0);
    assert!(
        ok["current"]["cases"][0]["note"]
            .as_str()
            .unwrap()
            .contains("Older baseline")
    );
    fs::write(d.path().join("implementation"), "changed").unwrap();
    exec(&d, &["test", "--memory", "128"], 1);
}

#[test]
fn variable_output_still_has_to_exist() {
    let d = suite("vary", "stdout='ignore'");
    let base = exec(&d, &["test", "--memory", "96"], 0);
    assert_eq!(
        base["baseline"]["cases"][0]["outputs"]["nonempty"][0],
        "vary"
    );
    fs::write(d.path().join("implementation"), "").unwrap();
    exec(&d, &["test", "--memory", "96"], 1);
}

#[test]
fn rejects_edited_tests_before_running_the_command() {
    let d = suite("products", "outputs=['export.bin']\nstdout='ignore'");
    exec(&d, &["baseline"], 0);
    fs::write(d.path().join("fixture"), "weakened").unwrap();
    let v = exec(&d, &["test"], 2);
    assert!(v["error"].as_str().unwrap().contains("Frozen"));
    exec(&d, &["baseline"], 2);
    exec(&d, &["baseline", "--replace"], 0);
    let f = d.path().join("potato.toml");
    fs::write(
        &f,
        fs::read_to_string(&f)
            .unwrap()
            .replace("outputs=['export.bin']", ""),
    )
    .unwrap();
    assert!(
        exec(&d, &["test"], 2)["error"]
            .as_str()
            .unwrap()
            .contains("definitions")
    );
}
#[test]
fn memory_pressure_in_child_is_accounted_and_enforced() {
    let d = suite("spawn", "stdout='ignore'");
    let v = exec(
        &d,
        &["test", "--memory", "128,24", "--cpu", "40", "--strict"],
        1,
    );
    let first = &v["profiles"][0]["cases"][0]["runs"][0];
    assert!(first["processes"].as_u64().unwrap() >= 2);
    assert!(first["peak_bytes"].as_u64().unwrap() > 40 * 1024 * 1024);
    assert!(first["problem"].is_null());
    assert!(first["trace"]["points"].as_array().unwrap().len() > 1);
    assert!(first["trace"]["processes"].as_array().unwrap().len() >= 2);
    assert_eq!(v["diagnoses"][0]["likely"], "Likely memory limit");
    assert!(v["profiles"][1]["cases"][0]["runs"][0]["problem"].is_string());
    #[cfg(target_os = "linux")]
    assert!(
        v["profiles"][1]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("OOM killer")
    );
    let html = fs::read_to_string(d.path().join(".potato/report.html")).unwrap();
    assert!(html.contains("1/2 failed"));
    assert!(!html.contains("<th>Change</th>"));
}
#[test]
fn bisects_the_commit_limit_in_steps() {
    let d = suite("memory", "stdout='ignore'");
    let v = exec(&d, &["test", "--find-limit", "16", "--cpu", "50"], 0);
    assert_eq!(v["search"], true);
    let trials = v["profiles"].as_array().unwrap();
    assert!(trials.len() <= 6);
    assert!(
        trials
            .iter()
            .any(|p| p["cases"][0]["runs"][0]["problem"].is_string())
    );
    assert!(trials.iter().all(|p| p["budget"]["cpu_percent"] == 50));
}
#[test]
fn runner_counts_must_be_present_positive_and_consistent() {
    let d = tempdir().unwrap();
    let write_count = |n, ms| {
        fs::write(
            d.path().join("summary.txt"),
            format!("Tests: {n} passed in {ms}ms"),
        )
        .unwrap()
    };
    let read = if cfg!(windows) {
        "'cmd.exe','/d','/c','type'"
    } else {
        "'cat'"
    };
    fs::write(
        d.path().join("potato.toml"),
        format!(
            r#"ceiling_mib=128
    [[workload]]
    name='Results'
    command=[{read},'summary.txt']
    stdout='ignore'
    count_pattern='Tests: ([0-9]+) passed'"#
        ),
    )
    .unwrap();
    write_count(0, 42);
    exec(&d, &["baseline"], 2);
    write_count(5, 2);
    exec(&d, &["baseline"], 0);
    write_count(5, 4);
    exec(&d, &["test", "--memory", "96"], 0);
    write_count(4, 1);
    exec(&d, &["test", "--memory", "96"], 1);
}
#[test]
fn reports_file_mismatch_before_generic_stdout_mismatch() {
    let d = tempdir().unwrap();
    let input = d.path().join("message");
    fs::write(&input, "first").unwrap();
    #[cfg(windows)]
    fs::write(
        d.path().join("write.cmd"),
        r#"@echo off
type message > "%POTATO_OUT%\message.txt"
type message
"#,
    )
    .unwrap();
    shell(
        &d,
        &[
            "init",
            "--ceiling-mib",
            "256",
            "--exact",
            "--repeat",
            "1",
            "--output",
            "message.txt",
        ],
        "call write.cmd",
        r#"tee "$POTATO_OUT/message.txt" < message"#,
    );
    exec(&d, &["baseline", "--memory", "128"], 0);
    fs::write(&input, "second").unwrap();
    let bad = exec(&d, &["test", "--memory", "128"], 1);
    let run = &bad["current"]["cases"][0]["runs"][0];
    assert_ne!(
        run["stdout_sha256"],
        bad["baseline"]["cases"][0]["runs"][0]["stdout_sha256"]
    );
    assert!(
        run["problem"].as_str().unwrap().contains("message.txt"),
        "{run}"
    );
}

#[test]
fn exact_stdout_mismatch_fails_even_when_the_process_succeeds() {
    let d = tempdir().unwrap();
    let input = d.path().join("message");
    fs::write(&input, "first").unwrap();
    shell(
        &d,
        &["init", "--ceiling-mib", "256", "--exact", "--repeat", "1"],
        "type message",
        "cat message",
    );
    exec(&d, &["baseline", "--memory", "128"], 0);
    fs::write(&input, "second").unwrap();
    let bad = exec(&d, &["test", "--memory", "128"], 1);
    let run = &bad["current"]["cases"][0]["runs"][0];
    assert_eq!(run["exit"], 0);
    assert_eq!(run["problem"], "Stdout differs from the baseline");
}

#[test]
fn unstable_stdout_has_no_output_badge() {
    let d = suite("random", "");
    let v = exec(&d, &["test", "--memory", "128"], 0);
    assert_eq!(v["output_checked"], false);
    assert!(v["baseline"]["cases"][0]["note"].is_string());
    let d = suite("random", "stdout='exact'");
    exec(&d, &["baseline"], 2);
    assert!(!d.path().join(".potato/baseline.json").exists());
}
#[test]
fn timeouts_and_output_floods_abort_the_reference() {
    for (mode, settings, expected) in [
        ("hold", "timeout_ms=250", "imeout"),
        ("overflow", "", "8 MiB"),
    ] {
        let d = suite(mode, settings);
        let r = exec(&d, &["baseline"], 2);
        assert!(r["error"].as_str().unwrap().contains(expected), "{r}");
        assert!(!d.path().join(".potato/baseline.json").exists());
    }
}
#[test]
fn cannot_check_stale_outputs_or_parent_paths() {
    for path in ["../fixture", "missing.bin"] {
        let d = suite("products", &format!("outputs=['{path}']"));
        exec(&d, &["baseline"], 2);
    }
}
#[test]
fn verifier_fails_even_if_executable_succeeds() {
    let verify = if cfg!(windows) {
        r"verify=['fc.exe','/b','fixture','{out}\export.bin']"
    } else {
        "verify=['cmp','fixture','{out}/export.bin']"
    };
    let d = suite("products", &format!("stdout='ignore'\n{verify}"));
    let base = exec(&d, &["baseline"], 0);
    assert_eq!(
        base["reference"]["cases"][0]["checks"][0],
        "external verifier"
    );
    fs::write(d.path().join("implementation"), "a silent regression").unwrap();
    let v = exec(&d, &["test"], 1);
    assert!(
        v["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("Verifier")
    );
}
#[test]
fn discover_without_running_and_init_with_spaces() {
    let d = tempdir().unwrap();
    fs::write(
        d.path().join("package.json"),
        r#"{"scripts":{"test":"echo unsafe > marker"}}"#,
    )
    .unwrap();
    let v = exec(&d, &["inspect"], 0);
    assert_eq!(
        v["detected"][0]["command"][0],
        if cfg!(windows) { "npm.cmd" } else { "npm" }
    );
    assert!(!d.path().join("marker").exists());
    shell(
        &d,
        &["init", "--ceiling-mib", "128", "--expect", "spaced words"],
        "echo spaced words",
        "echo spaced words",
    );
    exec(&d, &["init"], 2);
    exec(&d, &["test", "--memory", "96"], 0);
}
#[cfg(windows)]
#[test]
fn synthetic_window_click_reaches_the_right_job() {
    let d = suite(
        "check",
        r#"
    window_ms=140
    outputs=["click"]
    stdout="ignore"
    clicks=[{after_ms=30,class="PotatoTestWindow",control="PotatoTestWindow",x=5000,y=5000}]"#,
    );
    let v = exec(&d, &["test", "--memory", "128"], 0);
    let s = &v["profiles"][0]["cases"][0]["runs"][0];
    assert_eq!(s["clicks"], 1);
    assert!(s["ready_ms"].is_number());
}
#[cfg(windows)]
#[test]
fn visual_hash_detects_a_changed_window() {
    let d = suite("check", "window_ms=95\nvisual=true\nstdout='ignore'");
    let v = exec(&d, &["test", "--memory", "128"], 0);
    assert!(v["current"]["cases"][0]["runs"][0]["visual"].is_string());
    fs::write(d.path().join("implementation"), "dark").unwrap();
    let v = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        v["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("pixels")
    );
}

#[cfg(windows)]
mod gui_fixture {
    use super::*;
    use std::path::Path;
    use std::ptr;
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    unsafe extern "system" fn proc(h: HWND, msg: u32, w: usize, l: isize) -> isize {
        if matches!(msg, WM_PAINT | WM_PRINT | WM_PRINTCLIENT) {
            use windows_sys::Win32::Graphics::Gdi::*;
            let dark = fs::read_to_string("implementation").unwrap_or_default() == "dark";
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = if msg == WM_PAINT {
                    BeginPaint(h, &mut paint)
                } else {
                    w as HDC
                };
                PatBlt(dc, 0, 0, 100, 100, WHITENESS);
                PatBlt(dc, 0, 0, if dark { 75 } else { 25 }, 100, BLACKNESS);
                if msg == WM_PAINT {
                    EndPaint(h, &paint);
                }
            }
            return 0;
        }
        if msg == WM_LBUTTONUP && l == ((50 << 16) | 50) {
            let path = PathBuf::from(env::var_os("POTATO_OUT").unwrap()).join("click");
            let _ = fs::write(path, b"hit");
            return 0;
        }
        unsafe { DefWindowProcW(h, msg, w, l) }
    }
    pub fn window(_dir: &Path) {
        unsafe {
            let cls = windows_sys::w!("PotatoTestWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: cls,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                cls,
                WS_POPUP,
                -20000,
                -20000,
                100,
                100,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            assert!(!h.is_null());
            ShowWindow(h, SW_SHOWNOACTIVATE);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        }
    }
}

#[test]
fn mcp_requires_opt_in_and_reuses_only_the_saved_suite() {
    use std::io::Write;
    use std::process::Stdio;

    let d = suite("export", "stdout='ignore'\ncontains=['Done']");
    exec(&d, &["test", "--require-baseline", "--memory", "128"], 2);
    exec(&d, &["test", "--memory", "128"], 0);
    for allow in [false, true] {
        let mut cmd = potato();
        cmd.current_dir(d.path())
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if allow {
            cmd.arg("--allow-test");
        }
        let mut server = cmd.spawn().unwrap();
        let mut pipe = server.stdin.take().unwrap();
        for request in [
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"potato_results"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"potato_test","arguments":{"memory_mib":128}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"potato_test","arguments":{"command":"unexpected"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"potato_test","arguments":[]}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"potato_test","arguments":{"cpu_percent":0}}}"#,
        ] {
            writeln!(pipe, "{request}").unwrap();
        }
        drop(pipe);
        let output = server.wait_with_output().unwrap();
        assert!(output.status.success());
        let replies: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(replies.len(), 7);
        assert_eq!(
            replies[1]["result"]["tools"].as_array().unwrap().len(),
            if allow { 4 } else { 3 }
        );
        assert_eq!(replies[2]["result"]["isError"], false);
        if allow {
            let schema = &replies[1]["result"]["tools"][3]["inputSchema"];
            assert_eq!(schema["properties"]["memory_mib"]["maximum"], MAX_MIB);
        }
        assert_eq!(replies[3]["result"]["isError"], !allow);
        for reply in &replies[4..] {
            assert_eq!(reply["result"]["isError"], true);
        }
        assert_eq!(
            exec(&d, &["history"], 0).as_array().unwrap().len(),
            if allow { 2 } else { 1 }
        );
    }
}

#[test]
fn detects_writes_by_children_outside_the_project_and_rejects_stale_results() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let d = suite("outside-parent", "stdout='ignore'");
    let external = tempdir().unwrap();
    let path = external.path().join("nested space – test");
    fs::create_dir(&path).unwrap();
    fs::write(d.path().join("destination"), path.to_str().unwrap()).unwrap();
    fs::write(path.join("receipt.txt"), b"pre-existing").unwrap();
    let unrelated = path.join("unrelated.txt");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let noise = thread::spawn(move || {
        for _ in 0..2500 {
            if flag.load(Ordering::Relaxed) {
                break;
            }
            fs::write(&unrelated, b"background").unwrap();
            thread::sleep(Duration::from_millis(4));
        }
    });
    let base = exec(&d, &["baseline", "--memory", "128"], 0);
    stop.store(true, Ordering::Relaxed);
    noise.join().unwrap();
    let c = &base["reference"]["cases"][0];
    let rules = c["outside"].as_array().unwrap();
    for name in ["/receipt.txt", "/export-*.dat", "/final.csv"] {
        assert!(
            rules
                .iter()
                .any(|r| r["path"].as_str().unwrap().ends_with(name) && r["hashes"].is_array()),
            "{name} {rules:?}"
        );
    }
    for name in ["scratch.tmp", "stage.tmp", "unrelated.txt"] {
        assert!(!c.to_string().contains(name), "{name}");
    }
    let good = exec(&d, &["test", "--memory", "128"], 0);
    assert!(good["passed"].as_bool().unwrap());
    fs::write(d.path().join("implementation"), "different value").unwrap();
    let changed = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        changed["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("receipt.txt")
    );
    fs::write(path.join("receipt.txt"), "expected value").unwrap();
    fs::write(d.path().join("implementation"), "").unwrap();
    let stale = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        stale["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("fresh write")
    );
    assert_eq!(
        fs::read_to_string(path.join("receipt.txt")).unwrap(),
        "expected value"
    );
}

#[test]
fn declared_only_disables_external_watching() {
    let d = suite("outside-worker", "stdout='ignore'\ndeclared_only=true");
    let external = tempdir().unwrap();
    fs::write(
        d.path().join("destination"),
        external.path().to_str().unwrap(),
    )
    .unwrap();
    let result = exec(&d, &["test", "--memory", "128"], 0);
    assert_eq!(
        result["baseline"]["cases"][0]["runs"][0]["activity"]["source"],
        "off"
    );
    assert!(
        result["baseline"]["cases"][0]["outside"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn checks_cold_exports_without_reading_unrelated_files_on_first_sight() {
    let d = suite("outside-worker", "stdout='ignore'");
    let cfg = d.path().join("potato.toml");
    fs::write(
        &cfg,
        format!("cold=true\n{}", fs::read_to_string(&cfg).unwrap()),
    )
    .unwrap();
    let external = tempdir().unwrap();
    fs::write(
        d.path().join("destination"),
        external.path().to_str().unwrap(),
    )
    .unwrap();
    let base = exec(&d, &["test", "--memory", "128"], 0);
    let case = &base["baseline"]["cases"][0];
    assert_eq!(case["warmups"], 0);
    let rules = case["outside"].as_array().unwrap();
    for name in ["/receipt.txt", "/export-*.dat", "/final.csv"] {
        assert!(
            rules
                .iter()
                .any(|r| r["path"].as_str().unwrap().ends_with(name) && r["hashes"].is_array())
        );
    }
    let html = fs::read_to_string(d.path().join(".potato/report.html")).unwrap();
    assert!(html.contains("Learned"));
    assert!(!html.contains(">Fail</span>"));
    fs::write(d.path().join("implementation"), "wrong").unwrap();
    let bad = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        bad["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("receipt.txt")
    );
}

#[test]
fn changes_during_a_run_invalidate_the_measurement() {
    for (target, reason) in [("fixture", "Frozen"), ("potato.toml", "definitions")] {
        let d = suite("change-input", "declared_only=true\ncontains=['ok']");
        exec(&d, &["baseline", "--memory", "128"], 0);
        fs::write(d.path().join("mutate"), target).unwrap();
        let err = exec(&d, &["test", "--memory", "128"], 2);
        assert!(err["error"].as_str().unwrap().contains(reason), "{err}");
        assert!(!d.path().join(".potato/report.json").exists());
    }
}

#[test]
fn quick_run_history_and_report_work_without_a_saved_suite() {
    let d = tempdir().unwrap();
    shell(
        &d,
        &[
            "test",
            "--ceiling-mib",
            "256",
            "--repeat",
            "1",
            "--memory",
            "128",
        ],
        "echo ok",
        "echo ok",
    );
    let html = d.path().join(".potato/quick/report.html");
    fs::remove_file(&html).unwrap();
    let report = exec(&d, &["report"], 0);
    assert_eq!(d.path().join(report["html"].as_str().unwrap()), html);
    assert!(html.is_file());
    assert_eq!(exec(&d, &["history"], 0).as_array().unwrap().len(), 1);
}

#[test]
fn timeout_stops_worker_after_launcher_has_already_exited() {
    #[cfg(windows)]
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    let d = suite("leave-child", "timeout_ms=700\ndeclared_only=true");
    let err = exec(&d, &["baseline"], 2);
    assert!(err["error"].as_str().unwrap().contains("Timeout"), "{err}");
    let pid = fs::read_to_string(d.path().join("worker.pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    #[cfg(target_os = "linux")]
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        assert!(stat.contains(") Z "), "surviving child: {stat}");
    }
    #[cfg(windows)]
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if !h.is_null() {
            let status = WaitForSingleObject(h, 0);
            CloseHandle(h);
            assert_eq!(status, WAIT_OBJECT_0);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::{path::Path, time::Instant};

    // This runs inside the command Potato launched.
    pub(super) fn check_limits() {
        let groups = fs::read_to_string("/proc/self/cgroup").unwrap();
        let relative = groups.lines().find_map(|s| s.strip_prefix("0::/")).unwrap();
        let group = Path::new("/sys/fs/cgroup").join(relative);
        let read = |file: &str| fs::read_to_string(group.join(file)).unwrap();
        assert_eq!(read("pids.max").trim(), "96");
        assert_eq!(read("memory.oom.group").trim(), "1");
        if group.join("memory.swap.max").exists() {
            assert_eq!(read("memory.swap.max").trim(), "0");
        }
        match read("memory.max").trim() {
            "268435456" => assert_eq!(read("cpu.max").trim(), "100000 100000"),
            "67108864" => {
                assert_eq!(read("cpu.max").trim(), "20000 100000");
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(400) {
                    std::hint::spin_loop();
                }
                let stats = read("cpu.stat");
                assert!(
                    stats.lines().any(|line| line
                        .strip_prefix("nr_throttled ")
                        .is_some_and(|n| n.parse::<u64>().unwrap() > 0)),
                    "{stats}"
                );
            }
            value => panic!("Unexpected memory.max {value}"),
        }
    }

    #[test]
    fn kernel_throttles_cpu_and_removes_the_workload_group() {
        let d = suite("limits", "stdout='ignore'\ndeclared_only=true");
        // One available CPU makes 20% a real throttle even on large CI hosts.
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let cpus = status
            .lines()
            .find_map(|s| s.strip_prefix("Cpus_allowed_list:"))
            .unwrap();
        let first = cpus.trim().split(['-', ',']).next().unwrap();
        let child = Command::new("taskset")
            .args(["-c", first])
            .arg(potato().get_program())
            .args([
                "test",
                "--memory",
                "64",
                "--cpu",
                "20",
                "--strict",
                "--verbose",
            ])
            .current_dir(d.path())
            .stderr(process::Stdio::piped())
            .stdout(process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let root = PathBuf::from(env::var_os("POTATO_CGROUP").unwrap());
        assert!(!root.join(format!("potato-{pid}")).exists());
    }

    #[test]
    fn refuses_to_launch_without_resource_controls() {
        let d = tempdir().unwrap();
        let out = potato()
            .current_dir(d.path())
            .env("POTATO_CGROUP", d.path())
            .args([
                "test",
                "--json",
                "--ceiling-mib",
                "64",
                "--",
                "touch",
                "started",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stdout).contains("cgroup v2"));
        assert!(!d.path().join("started").exists());
    }

    #[test]
    fn rejects_desktop_checks_before_launch() {
        let d = tempdir().unwrap();
        let error = exec(
            &d,
            &["test", "--window-ms", "100", "--", "touch", "started"],
            2,
        );
        assert!(error["error"].as_str().unwrap().contains("require Windows"));
        assert!(!d.path().join("started").exists());
    }
}

#[test]
fn recognizes_stable_regions_and_varying_names() {
    let d = suite("vary-content", "stdout='ignore'");
    let config = d.path().join("potato.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("repeat=1", "repeat=3"),
    )
    .unwrap();
    exec(&d, &["baseline", "--memory", "128"], 0);
    exec(&d, &["test", "--memory", "128"], 0);
    for (mode, reason) in [("short", "length changed"), ("changed", "Stable region")] {
        fs::write(d.path().join("implementation"), mode).unwrap();
        let bad = exec(&d, &["test", "--memory", "128"], 1);
        assert!(
            bad["current"]["cases"][0]["runs"][0]["problem"]
                .as_str()
                .unwrap()
                .contains(reason)
        );
    }
    let d = suite("renamed", "stdout='ignore'");
    exec(&d, &["baseline", "--memory", "128"], 0);
    exec(&d, &["test", "--memory", "128"], 0);
    fs::write(d.path().join("implementation"), "bad").unwrap();
    let bad = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        bad["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("varying filename")
    );
}

#[test]
fn discovers_inputs_and_examples_without_executing_project_code() {
    let d = tempdir().unwrap();
    let dir = d.path().join("fixtures");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("one no extension"), "alpha").unwrap();
    fs::write(dir.join("two.unknown"), "beta").unwrap();
    fs::write(dir.join("ignored"), "private").unwrap();
    fs::write(d.path().join(".gitignore"), "fixtures/ignored\n").unwrap();
    fs::write(
        d.path().join("README"),
        "$ widget transform fixtures/two.unknown\n$ widget --help > marker\n",
    )
    .unwrap();
    let info = exec(&d, &["inspect"], 0);
    assert_eq!(info["suggestions"]["examples"].as_array().unwrap().len(), 1);
    assert_eq!(info["suggestions"]["inputs"].as_array().unwrap().len(), 2);
    assert!(!d.path().join("marker").exists());
    let plan = exec(
        &d,
        &[
            "init",
            "--inputs",
            "auto",
            "--ceiling-mib",
            "128",
            "--",
            "widget",
            "{input}",
        ],
        0,
    );
    assert_eq!(
        plan["workload"][0]["command"][1],
        "./fixtures/one no extension"
    );
    assert_eq!(plan["workload"].as_array().unwrap().len(), 2);
    let expanded = exec(
        &d,
        &[
            "--config",
            "another.toml",
            "init",
            "--inputs",
            "fixtures/*",
            "--",
            "widget",
            "{input}",
        ],
        0,
    );
    assert_eq!(plan["workload"], expanded["workload"]);
}

#[test]
fn throttles_and_interrupts_only_the_requested_fixture() {
    for (mode, config) in [
        (
            "get-fixture",
            "conditions={http_file='input',http_kib_s=16,http_delay_ms=15,http_cut_after=16}",
        ),
        ("read-paced", "stdin='input'\nconditions={stdin_kib_s=16}"),
    ] {
        let d = suite(mode, &format!("stdout='ignore'\noutputs=['out']\n{config}"));
        fs::write(d.path().join("input"), [7; 1024]).unwrap();
        let r = exec(&d, &["test", "--memory", "128"], 0);
        assert!(r["workloads"][0]["current"]["elapsed_ms"].as_u64().unwrap() >= 60);
        assert_eq!(r["workloads"][0]["lowest_pass"]["memory_mib"], 128);
        fs::write(d.path().join("input"), "changed").unwrap();
        exec(&d, &["test", "--memory", "128"], 2);
    }
}

#[test]
fn exports_private_cards_and_rejects_missing_regression_reference() {
    let d = suite("export", "stdout='ignore'");
    exec(&d, &["test", "--fail-on-regression"], 2);
    exec(&d, &["test", "--memory", "128"], 0);
    let card = d.path().join(".potato/report.card.svg");
    let public = fs::read_to_string(&card).unwrap();
    assert!(!public.contains("Check") && !public.contains("result.any"));
    exec(&d, &["report", "--title", "A </script> & B"], 0);
    let svg = fs::read_to_string(&card).unwrap();
    assert!(svg.contains("A &lt;/script&gt; &amp; B") && !svg.contains("</script>"));
    assert!(d.path().join(".potato/report.card.html").is_file());
}
#[test]
fn memory_regression_can_fail_ci_with_all_profiles_passing() {
    let d = suite("grow", "stdout='ignore'");
    let config = d.path().join("potato.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("repeat=1", "repeat=3"),
    )
    .unwrap();
    exec(&d, &["baseline", "--memory", "128"], 0);
    fs::write(d.path().join("implementation"), "grow").unwrap();
    let r = exec(&d, &["test", "--memory", "128", "--fail-on-regression"], 1);
    assert_eq!(r["regression_gate"], true);
    assert_eq!(r["workloads"][0]["current"]["passed"], true);
    assert_eq!(r["workloads"][0]["lowest_pass"]["memory_mib"], 128);
    assert!(
        r["workloads"][0]["regressions"]
            .as_array()
            .unwrap()
            .contains(&Value::from("Memory increased"))
    );
    assert!(r["workloads"][0]["spike"]["growth_bytes"].as_u64().unwrap() > 0);
}

#[test]
fn deep_baseline_learns_volatile_fields_and_preserves_stable_ones() {
    let d = suite("structured", "stdout='ignore'");
    let config = d.path().join("potato.toml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("repeat=1", "repeat=3"),
    )
    .unwrap();
    let r = exec(&d, &["test", "--deep", "--memory", "128"], 0);
    assert_eq!(r["deep"][0]["name"], "Check <output>");
    let html = fs::read_to_string(d.path().join(".potato/report.html")).unwrap();
    assert!(html.contains("Deep profile") && html.contains("1 stable fields, 1 variable"));
    fs::write(d.path().join("implementation"), "wrong").unwrap();
    let failed = exec(&d, &["test", "--memory", "128"], 1);
    assert!(
        failed["current"]["cases"][0]["runs"][0]["problem"]
            .as_str()
            .unwrap()
            .contains("Decoded JSON")
    );
}

#[test]
fn virtual_disk_retries_and_rejects_overflow() {
    let d = suite(
        "disk",
        "stdout='ignore'\noutputs=['disk/report']\nconditions={virtual_disk=true,disk_capacity_kib=1,disk_kib_s=64,disk_latency_ms=3,disk_cut_after=2,http_file='fixture'}",
    );
    let result = exec(&d, &["test", "--memory", "128"], 0);
    assert!(result["current"]["cases"][0]["runs"][0]["files"]["disk/report"].is_string());
}

#[cfg(windows)]
#[test]
fn paced_windows_path_reads_without_a_service() {
    let d = suite(
        "pipe-input",
        "stdout='ignore'\noutputs=['ok']\nconditions={virtual_disk=true,disk_kib_s=128,http_file='fixture'}",
    );
    fs::write(d.path().join("fixture"), [5; 16384]).unwrap();
    let r = exec(&d, &["test", "--memory", "128"], 0);
    assert!(r["workloads"][0]["current"]["elapsed_ms"].as_u64().unwrap() >= 120);
}

#[test]
fn relative_and_overlapping_freeze_patterns_pin_inputs_once() {
    let d = suite("export", "stdout='ignore'");
    let root = d.path();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("data/a"), b"test").unwrap();
    fs::write(root.join("other"), b"unrelated").unwrap();
    let path = root.join("potato.toml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(
            "freeze=[\"fixture\"]",
            "freeze=['./fixture','./data/*','data/a']\n",
        ),
    )
    .unwrap();
    let baseline = exec(&d, &["baseline", "--memory", "128"], 0);
    let files = baseline["frozen"]["files"].as_object().unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.contains_key("fixture") && files.contains_key("data/a"));
    fs::write(root.join("other"), "changed").unwrap();
    exec(&d, &["test", "--memory", "128"], 0);
    fs::write(root.join("data/a"), "changed").unwrap();
    exec(&d, &["test", "--memory", "128"], 2);
}
