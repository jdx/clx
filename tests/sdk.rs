#![cfg(unix)]

use serde_json::Value;
use std::process::Command;

#[test]
fn standalone_and_nested_sdks_keep_output_and_failure() {
    let dir = tempfile::tempdir().unwrap();
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_clx"));
    let path = std::env::join_paths(
        std::iter::once(cli.parent().unwrap().to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for (exe, arg, script) in [
        (
            "sh",
            "-c",
            r#". sdk/clx.sh; inner() { clx_activity Child echo output; }; clx_activity Parent inner; clx_activity Fail false"#,
        ),
        (
            "python3",
            "-c",
            "from clx import activity\nwith activity('Parent'):\n with activity('Child'): print('output')\nwith activity('Fail'): raise SystemExit(1)",
        ),
        (
            "node",
            "--input-type=module",
            r#"import { activity } from './sdk/clx.mjs';
await activity('Parent',()=>activity('Child',()=>console.log('output')));
try { await activity('Fail',()=>{throw Error()}) } catch { process.exitCode=1 }"#,
        ),
    ] {
        if Command::new(exe).arg("--version").output().is_err() {
            continue;
        }
        for hosted in [false, true] {
            let events = dir.path().join(exe);
            let mut cmd = if hosted {
                let mut c = Command::new(cli);
                c.args(["run", "--format", "ci", "--events"])
                    .arg(&events)
                    .args(["--", exe]);
                c
            } else {
                Command::new(exe)
            };
            cmd.env("PATH", &path)
                .env("PYTHONPATH", "sdk")
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env_remove("CLX_PROGRESS_FD")
                .env_remove("CLX_PROTOCOL_VERSION")
                .env_remove("CLX_NO_PROGRESS")
                .env_remove("CLX_HISTORY")
                .arg(arg);
            if exe == "node" {
                cmd.arg("-e");
            }
            let out = cmd.arg(script).output().unwrap();
            assert_eq!(out.stdout, b"output\n", "{exe}: {out:?}");
            assert_eq!(out.status.code(), Some(1), "{exe}: {out:?}");
            if hosted {
                let rows = std::fs::read_to_string(events)
                    .unwrap()
                    .lines()
                    .map(|s| serde_json::from_str::<Value>(s).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(rows.len(), 6, "{exe}: {rows:?}");
                assert_eq!(rows[1]["parent"], rows[0]["id"]);
                assert_eq!(rows[5]["outcome"], "failure");
            }
        }
    }
}
