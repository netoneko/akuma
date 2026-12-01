use std::fs;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn json_counts_overlapping_roots_once() {
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join("target")).unwrap();
    fs::write(dir.join("a.rs"), "// comment\n\nfn main() {}\n").unwrap();
    fs::write(dir.join("target/ignored.rs"), "fn ignored() {}\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .arg("--json")
        .arg(&dir)
        .arg(dir.join("a.rs"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for field in ["files", "code", "comment", "blank"] {
        assert_eq!(report["total"][field], 1, "{field}");
    }
    assert_eq!(report["by_file"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unsupported_options_fail() {
    let output = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .arg("--not-a-real-option")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported option"));
}

#[test]
fn physical_counts_match_python_on_rust_fixture() {
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-reference-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let fixture = dir.join("fixture.rs");
    fs::write(&fixture, "// comment\n\nfn f<'a>(x: &'a str) {\n  let s = r#\"/* text */\"#;\n  /* outer\n   /* nested */\n  */\n}\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .arg("--json")
        .arg(&fixture)
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
    let reference = Command::new("python3").arg("-c").arg("import json,runpy,sys; m=runpy.run_path(sys.argv[1]); c=m['count_file'](sys.argv[2],sys.argv[2],m['RUST'],True); print(json.dumps({'code':c.code+c.test_code,'comment':c.comment+c.test_comment,'blank':c.blank+c.test_blank}))").arg(script).arg(&fixture).output().unwrap();
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let expected: serde_json::Value = serde_json::from_slice(&reference.stdout).unwrap();
    for field in ["code", "comment", "blank"] {
        assert_eq!(report["total"][field], expected[field], "{field}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn revision_reads_committed_content_without_touching_worktree() {
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-git-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    fs::write(dir.join("sample.rs"), "fn f() {}\n").unwrap();
    git(&["add", "sample.rs"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    fs::write(dir.join("sample.rs"), "fn f() {}\nfn g() {}\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--rev", "HEAD", "--json", "sample.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["total"]["prod_code"], 1);
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
    let py = Command::new("python3")
        .arg(script)
        .args(["--rev", "HEAD", "--json", "sample.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        py.status.success(),
        "{}",
        String::from_utf8_lossy(&py.stderr)
    );
    let expected: serde_json::Value = serde_json::from_slice(&py.stdout).unwrap();
    assert_eq!(report, expected);
    assert_eq!(
        fs::read_to_string(dir.join("sample.rs")).unwrap(),
        "fn f() {}\nfn g() {}\n"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--vs", "HEAD", "sample.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Delta: HEAD  ->  working tree"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn linux_audit_matches_python_for_synthetic_build() {
    if Command::new("unifdef").arg("-V").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-linux-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let src = dir.join("src");
    let obj = dir.join("obj");
    fs::create_dir_all(src.join("drivers/net")).unwrap();
    fs::create_dir_all(obj.join("include/generated")).unwrap();
    fs::create_dir_all(obj.join("drivers/net")).unwrap();
    fs::write(src.join("Kconfig"), "config FOO\nconfig BAR\n").unwrap();
    fs::write(
        obj.join("include/generated/autoconf.h"),
        "#define    CONFIG_FOO   1\n",
    )
    .unwrap();
    let source = src.join("drivers/net/test.c");
    fs::write(
        &source,
        "#if IS_ENABLED(CONFIG_FOO)\nint yes;\n#else\nint no;\n#endif\n#if CONFIG_BAR\nint no2;\n#endif\n",
    )
    .unwrap();
    fs::write(
        obj.join("drivers/net/.test.o.cmd"),
        format!("source_test.o := {}\n", source.display()),
    )
    .unwrap();
    let plain = src.join("drivers/net/plain.c");
    fs::write(&plain, "int plain;\n").unwrap();
    fs::write(
        obj.join("drivers/net/.plain.o.cmd"),
        format!("source_plain.o := {}\n", plain.display()),
    )
    .unwrap();
    fs::create_dir_all(src.join("tools")).unwrap();
    fs::create_dir_all(obj.join("tools")).unwrap();
    let host = src.join("tools/host.c");
    fs::write(&host, "int host;\n").unwrap();
    fs::write(
        obj.join("tools/.host.o.cmd"),
        format!("source_host.o := {}\n", host.display()),
    )
    .unwrap();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
    let py = Command::new("python3")
        .arg(script)
        .arg("--linux")
        .arg(&src)
        .arg(&obj)
        .arg("--json")
        .output()
        .unwrap();
    let rs = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .arg("--linux")
        .arg(&src)
        .arg(&obj)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        py.status.success(),
        "{}",
        String::from_utf8_lossy(&py.stderr)
    );
    assert!(
        rs.status.success(),
        "{}",
        String::from_utf8_lossy(&rs.stderr)
    );
    let expected: serde_json::Value = serde_json::from_slice(&py.stdout).unwrap();
    let actual: serde_json::Value = serde_json::from_slice(&rs.stdout).unwrap();
    assert_eq!(actual, expected);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mixed_language_json_matches_python() {
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-mixed-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("a.rs"),
        "#[cfg(test)]\nfn test() {}\nfn live() {}\n",
    )
    .unwrap();
    fs::write(dir.join("b.c"), "/* comment */\nchar c = '\"'; // code\n").unwrap();
    fs::write(dir.join("c.sh"), "# comment\necho yes\n").unwrap();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
    let py = Command::new("python3")
        .arg(script)
        .args(["--all-languages", "--json"])
        .arg(&dir)
        .current_dir(&dir)
        .output()
        .unwrap();
    let rs = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--all-languages", "--json"])
        .arg(&dir)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        py.status.success(),
        "{}",
        String::from_utf8_lossy(&py.stderr)
    );
    assert!(
        rs.status.success(),
        "{}",
        String::from_utf8_lossy(&rs.stderr)
    );
    let expected: serde_json::Value = serde_json::from_slice(&py.stdout).unwrap();
    let actual: serde_json::Value = serde_json::from_slice(&rs.stdout).unwrap();
    assert_eq!(actual, expected);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn self_test_runs_without_python() {
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .arg("--self-test")
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn elf_report_attributes_demangled_symbols() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-elf-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin = dir.join("bin");
    let source = dir.join("fixture/src");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("lib.rs"), "fn f() {}\n").unwrap();
    fs::write(
        bin.join("cargo"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' 'fixture v1.0.0 ({})'\n",
            dir.join("fixture").display()
        ),
    )
    .unwrap();
    fs::write(bin.join("rust-nm"),"#!/bin/sh\nprintf '%s\\n' '0000 0000000000000020 T fixture::foo' '0020 0000000000000008 T core::bar'\n").unwrap();
    for name in ["cargo", "rust-nm"] {
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--top", "0", "--elf", "dummy.elf"])
        .arg(&source)
        .env("PATH", &bin)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let fixture = text
        .lines()
        .find(|l| l.starts_with("fixture ") && l.contains("ws"))
        .expect("ELF crate row");
    assert!(fixture.split_whitespace().any(|v| v == "32"), "{fixture}");
    assert!(text.contains("core+alloc 8 B"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn external_report_counts_resolved_library_sources() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-external-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin = dir.join("bin");
    let source = dir.join("third/src");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&source).unwrap();
    fs::write(dir.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(
        source.join("lib.rs"),
        "fn live() {}\n#[test]\nfn test() {}\n",
    )
    .unwrap();
    let metadata=serde_json::json!({"packages":[{"name":"third","version":"1.0.0","source":"registry+fixture","manifest_path":dir.join("third/Cargo.toml")}]}).to_string();
    fs::write(bin.join("cargo"),format!("#!/bin/sh\ncase \"$1\" in tree) printf '%s\\n' 'third v1.0.0';; metadata) printf '%s\\n' '{metadata}';; esac\n")).unwrap();
    fs::set_permissions(bin.join("cargo"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--top", "0", "--external"])
        .arg(&source)
        .env("PATH", &bin)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("third 1.0.0"), "{text}");
    assert!(text.contains("1 crates"), "{text}");
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn platform_buckets_use_each_target_dependency_graph() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-platforms-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for name in ["shared", "arm", "x86"] {
        let source = dir.join("crates").join(name).join("src");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("lib.rs"), "fn f() {}\n").unwrap();
    }
    fs::write(dir.join("crates/shared/src/tests.rs"), "fn check() {}\n").unwrap();
    let cargo = bin.join("cargo");
    fs::write(&cargo, format!(
        "#!/bin/sh\nprintf '%s\\n' 'shared v1.0.0 ({0}/crates/shared)'\ncase \"$*\" in *aarch64-unknown-none*) printf '%s\\n' 'arm v1.0.0 ({0}/crates/arm)' ;; *x86_64-unknown-none*) printf '%s\\n' 'x86 v1.0.0 ({0}/crates/x86)' ;; esac\n",
        dir.display()
    )).unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--json", "crates"])
        .env("PATH", &bin)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for (bucket, name) in [
        ("shared crates", "shared"),
        ("aarch64-only crates", "arm"),
        ("amd64-only crates", "x86"),
    ] {
        assert_eq!(
            report["by_platform"][bucket]["components"],
            serde_json::json!([format!("crates/{name}")])
        );
        assert_eq!(
            report["by_platform"][bucket]["files"],
            if name == "shared" { 2 } else { 1 }
        );
    }
    assert_eq!(report["by_platform"]["shared crates"]["test_files"], 1);
    assert_eq!(report["by_platform"]["shared crates"]["test_code"], 1);
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn binary_only_report_does_not_query_dependency_graph() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-bin-only-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    let cargo = dir.join("bin/cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\nprintf called > '{}'\nexit 1\n",
            dir.join("called").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--json", "src"])
        .env("PATH", dir.join("bin"))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["by_platform"]["kernel bin"]["files"], 1);
    assert!(!dir.join("called").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn revision_pipeline_handles_many_blobs_in_order() {
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-batch-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    for i in 0..1700 {
        fs::write(
            dir.join(format!("src/f{i:04}.rs")),
            format!(
                "// file {i}\n{}#[cfg(test)]\nfn test() {{}}\n",
                "fn live() {}\n".repeat(32)
            ),
        )
        .unwrap();
    }
    git(&["add", "src"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    assert_eq!(
        run(&["--rev", "HEAD", "--json", "src"]),
        run(&["--json", "src"])
    );
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn overlapping_roots_and_symlink_files_are_deduplicated() {
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().join(format!(
        "akuma-cloc-symlink-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(dir.join("src/nested")).unwrap();
    fs::write(dir.join("src/a.rs"), "fn a() {}\n").unwrap();
    fs::write(dir.join("src/nested/b.rs"), "fn b() {}\n").unwrap();
    symlink("a.rs", dir.join("src/alias.rs")).unwrap();
    fs::hard_link(dir.join("src/a.rs"), dir.join("src/hardlink.rs")).unwrap();
    symlink("nested", dir.join("src/alias_dir")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_akuma-cloc"))
        .args(["--json", "src", "src/./a.rs", "src/alias.rs", "src/nested"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["total"]["files"], 3);
    assert_eq!(report["total"]["code"], 3);
    fs::remove_dir_all(dir).unwrap();
}
