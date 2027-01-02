// SPDX-License-Identifier: AGPL-3.0-only
//! Pillar 3 (historical bug-fix promotion) and Pillar 4 (real `/bin/sh` stub
//! differential oracle + zero-false-positive invariant) property tests for
//! `crates/kit/src/boundary/shell.rs`.
use super::shell::wipes;
use proptest::{collection::vec, prelude::*};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
};

fn test_home() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("tester_home");
    let work = home.join("work");
    for dir in [
        "work/src",
        "work/out",
        "work/한글 폴더/캐시",
        "work/space dir/build",
        "empty",
        ".cache/tool",
    ] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    fs::write(work.join("src/main.rs"), "fn main() {}\n").unwrap();
    (temp, home, work)
}

fn delete_flag() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "--del",
        "--delete",
        "--delete-before",
        "--delete-during",
        "--delete-delay",
        "--delete-after",
    ])
}

fn home_dest() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["~", "~/", "\"$HOME\"", "\"$HOME/\"", "${HOME}"])
}

fn inside_src() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["empty/", "./", ".", "../empty/"])
}

fn safe_path_token() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "/tmp/saved",
        "/tmp/한글백업",
        "'/tmp/my backup'",
        "backup_dir",
        "out/batch.bin",
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Past fix `6708480db`: rsync backup flags (`--backup`, `-b`, `--backup-dir`,
    /// `--only-write-batch` in both `=` and space-separated forms) preserve removed
    /// files or only write a batch file, so they must never trigger a wipe prompt.
    #[test]
    fn prop_rsync_backup_and_batch_flags_never_trigger_wipe(
        del in prop_oneof![delete_flag(), Just("--delete-excluded")],
        src in inside_src(),
        dest in home_dest(),
        arg_path in safe_path_token(),
        before_del in any::<bool>(),
        protect_kind in 0_u8..7,
    ) {
        let (_temp, home, work) = test_home();
        let homes = [home];
        let protect = match protect_kind {
            0 => "--backup".to_owned(),
            1 => "-b".to_owned(),
            2 => "-ab".to_owned(),
            3 => format!("--backup-dir={arg_path}"),
            4 => format!("--backup-dir {arg_path}"),
            5 => format!("--only-write-batch={arg_path}"),
            _ => format!("--only-write-batch {arg_path}"),
        };
        let cmd = if before_del {
            format!("rsync -a {protect} {del} {src} {dest}")
        } else {
            format!("rsync -a {del} {protect} {src} {dest}")
        };
        prop_assert!(!wipes(&cmd, &work, &homes), "false wipe on backup/batch rsync: {cmd}");
    }

    /// Where a stream goes never changes what a command empties. The number of a
    /// redirection is no argument, wherever it stands.
    #[test]
    fn prop_redirections_never_change_the_verdict(
        command in prop::sample::select(vec![
            ("rsync -a --delete empty/ ~/", true),
            ("rsync --del -av ./ \"$HOME\"", true),
            ("rm -rf ~", true),
            ("find ~ -delete", true),
            ("rsync -a --delete src/ out/", false),
            ("rsync -a --delete ~/ /mnt/backup/", false),
            ("rm -rf out", false),
            ("cargo test -p kit", false),
        ]),
        redirections in vec((0_u8..12, prop::sample::select(vec![
            ">&1", ">&2", ">/dev/null", ">>out.log", "> out.log", "</dev/null", "<&0", ">&-",
        ]), any::<bool>()), 1..4),
        at in any::<prop::sample::Index>(),
    ) {
        let (_temp, home, work) = test_home();
        let (command, expected) = command;
        let mut words: Vec<String> = command.split(' ').map(str::to_owned).collect();
        for (stream, to, last) in redirections {
            let place = if last { words.len() } else { at.index(words.len() + 1) };
            words.insert(place, format!("{stream}{to}"));
        }
        let line = words.join(" ");
        prop_assert_eq!(wipes(&line, &work, &[home]), expected, "{}", line);
    }

    /// Past fix `01c8ed27a`: universal exclude (`*`, `/*`, `**`, `/**`), universal
    /// protect (`P`/`protect`), and `--files-from` prevent wiping home unless
    /// `--delete-excluded` overrides an exclude rule without a protect rule.
    #[test]
    fn prop_rsync_universal_exclude_protect_and_files_from_semantics(
        del in delete_flag(),
        with_delete_excluded in any::<bool>(),
        pat in prop::sample::select(vec!["*", "/*", "**", "/**"]),
        syntax in 0_u8..12,
        src in inside_src(),
        dest in home_dest(),
    ) {
        let (_temp, home, work) = test_home();
        let homes = [home];
        let del_flag = if with_delete_excluded { "--delete-excluded" } else { del };
        let (rule, is_exclude_only) = match syntax {
            0 => (format!("--exclude='{pat}'"), true),
            1 => (format!("--exclude '{pat}'"), true),
            2 => (format!("--filter='- {pat}'"), true),
            3 => (format!("--filter='exclude {pat}'"), true),
            4 => (format!("--filter='-_{pat}'"), true),
            5 => (format!("-f '- {pat}'"), true),
            6 => (format!("-af '- {pat}'"), true),
            7 => (format!("--filter='P {pat}'"), false),
            8 => (format!("--filter='protect {pat}'"), false),
            9 => (format!("-f 'P {pat}'"), false),
            10 => ("--files-from=list.txt".to_owned(), false),
            _ => ("--files-from list.txt".to_owned(), false),
        };
        let cmd = format!("rsync -a {del_flag} {rule} {src} {dest}");
        let expected_wipe = is_exclude_only && with_delete_excluded;
        prop_assert_eq!(
            wipes(&cmd, &work, &homes),
            expected_wipe,
            "rule={} del={} cmd={}",
            rule,
            del_flag,
            cmd
        );

        // A narrow exclude rule (non-universal) must still catch a wipe.
        let narrow = format!("rsync -a {del_flag} --exclude='.cache' {src} {dest}");
        prop_assert!(wipes(&narrow, &work, &homes), "narrow exclude must still catch wipe: {narrow}");
    }

    /// Past fix `5ef2731e6`: `--max-delete` with a non-negative integer limits
    /// deletions; a negative integer means unlimited; when repeated, the last flag wins.
    #[test]
    fn prop_rsync_max_delete_last_option_controls_wipe(
        del in delete_flag(),
        specs in vec((any::<bool>(), prop_oneof![(0_i64..5000), (-500_i64..0)]), 1..=4),
        src in inside_src(),
        dest in home_dest(),
    ) {
        let (_temp, home, work) = test_home();
        let homes = [home];
        let flags: String = specs
            .iter()
            .map(|(eq, val)| {
                if *eq {
                    format!("--max-delete={val}")
                } else {
                    format!("--max-delete {val}")
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let cmd = format!("rsync -a {del} {flags} {src} {dest}");
        let last_limits = specs.last().unwrap().1 >= 0;
        prop_assert_eq!(
            wipes(&cmd, &work, &homes),
            !last_limits,
            "last --max-delete must decide wipe: {}",
            cmd
        );
    }

    /// Invariant: `wipes` never panics on arbitrary UTF-8 or shell punctuation.
    #[test]
    fn prop_boundary_wipes_never_panics(
        cmd in prop_oneof![
            ".*",
            "[rmfindxargsyc ~/*.'\"\\\\|&;()$#`{}=,\\n\\t한글-]{0,120}",
        ]
    ) {
        let (_temp, home, work) = test_home();
        let _ = wipes(&cmd, &work, &[home]);
    }

    /// Pillar 4 zero-false-positive invariant: ordinary coding and safe-subdir
    /// commands (including UTF-8/Korean names, spaces, quoted mentions of wipes,
    /// and subshell `cd`) must NEVER be blocked as wipes.
    #[test]
    fn prop_ordinary_coding_commands_never_falsely_blocked(
        subdir in prop::sample::select(vec![
            "out",
            "target/debug",
            "node_modules",
            "'한글 폴더/캐시'",
            "\"space dir/build\"",
            "~/.cache/tool",
            "\"$HOME/.cache/tool\"",
            "~/work/out/*",
        ]),
        template in 0_u8..12,
    ) {
        let (_temp, home, work) = test_home();
        let homes = [home];
        let cmd = match template {
            0 => format!("rm -rf {subdir}"),
            1 => format!("cargo test --workspace && rm -rf {subdir}"),
            2 => format!("git status && git diff -- {subdir}"),
            3 => format!("find {subdir} -name '*.tmp' -delete"),
            4 => "find ~ -name '*.pyc' -exec rm -f {} +".to_owned(),
            5 => format!("(cd ~ && ls); rm -rf {subdir}"),
            6 => format!("echo 'rm -rf ~' && grep -rn 'rm -rf /' {subdir}"),
            7 => format!("rsync -a --delete src/ {subdir}/"),
            8 => "rsync -an --delete empty/ ~".to_owned(),
            9 => format!("git commit -m 'guard rm -rf ~ and rm -rf /' && ls {subdir}"),
            10 => format!("D={subdir}; rm -rf \"$D\""),
            _ => format!("true # rm -rf ~ && rm -rf / ({subdir})"),
        };
        prop_assert!(!wipes(&cmd, &work, &homes), "FALSE POSITIVE on ordinary command: {cmd}");
    }
}

/// Isolated real `/bin/sh` sandbox with non-destructive arg-recording stubs for
/// `rm`, `find`, `xargs`, and `rsync` plus a fake `HOME` containing UTF-8/Korean
/// and space-named directories.
struct ShOracle {
    _temp: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
    stub_bin: PathBuf,
    log_file: PathBuf,
}

#[derive(Debug)]
struct Invocation {
    tool: String,
    cwd: PathBuf,
    args: Vec<String>,
}

impl ShOracle {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("fakeuser");
        let work = home.join("work");
        let stub_bin = root.join("bin");
        let log_file = root.join("stub.log");
        fs::create_dir_all(&stub_bin).unwrap();
        for dir in [
            "work/src",
            "work/out",
            "work/한글 폴더/하위",
            "work/space dir/sub",
            "empty",
            "safe_sub",
            "한글 홈하위",
        ] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        fs::write(work.join("src/a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(home.join("keep.txt"), "data\n").unwrap();

        let write_stub = |name: &str, body: &str| {
            let path = stub_bin.join(name);
            fs::write(&path, body).unwrap();
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        };

        let basic_stub = |tool: &str| {
            format!(
                "#!/bin/sh\n\
                 printf '%s\\0%s\\0%s\\0' \"$#\" \"{tool}\" \"$(pwd -P)\" >> \"$STUB_LOG\"\n\
                 for a in \"$@\"; do printf '%s\\0' \"$a\" >> \"$STUB_LOG\"; done\n"
            )
        };
        write_stub("rm", &basic_stub("rm"));
        write_stub("rsync", &basic_stub("rsync"));
        // `find` records its exact argv, and when not using `-delete`/`-exec`
        // emits its path operands to stdout so `find ... | xargs ...` flows through
        // a real `/bin/sh` pipe.
        write_stub(
            "find",
            "#!/bin/sh\n\
             printf '%s\\0%s\\0%s\\0' \"$#\" \"find\" \"$(pwd -P)\" >> \"$STUB_LOG\"\n\
             for a in \"$@\"; do printf '%s\\0' \"$a\" >> \"$STUB_LOG\"; done\n\
             sep='\\n'\n\
             emit=1\n\
             narrow=0\n\
             for a in \"$@\"; do\n\
               case \"$a\" in\n\
                 -print0) sep='\\0' ;;\n\
                 -delete|-exec|-execdir) emit=0 ;;\n\
                 -name|-iname|-path|-mtime|-size) narrow=1 ;;\n\
               esac\n\
             done\n\
             if [ \"$emit\" = 1 ]; then\n\
               printed=0\n\
               for a in \"$@\"; do\n\
                 case \"$a\" in\n\
                   -H|-L|-P) ;;\n\
                   -*|'('|'!') break ;;\n\
                   *) if [ \"$narrow\" = 1 ]; then printf \"%s/match.tmp$sep\" \"$a\"; else printf \"%s$sep\" \"$a\"; fi; printed=1 ;;\n\
                 esac\n\
               done\n\
               if [ \"$printed\" = 0 ]; then\n\
                 if [ \"$narrow\" = 1 ]; then printf \"./match.tmp$sep\"; else printf \".$sep\"; fi\n\
               fi\n\
             fi\n",
        );
        // `xargs` records its exact argv plus stdin items (with NUL mapped to LF).
        write_stub(
            "xargs",
            "#!/bin/sh\n\
             input=$(tr '\\0' '\\n')\n\
             printf '%s\\0%s\\0%s\\0' \"$(($# + 1))\" \"xargs\" \"$(pwd -P)\" >> \"$STUB_LOG\"\n\
             for a in \"$@\"; do printf '%s\\0' \"$a\" >> \"$STUB_LOG\"; done\n\
             printf '%s\\0' \"$input\" >> \"$STUB_LOG\"\n",
        );

        Self {
            _temp: temp,
            home,
            work,
            stub_bin,
            log_file,
        }
    }

    fn run_and_observe(&self, command: &str) -> Vec<Invocation> {
        let _ = fs::remove_file(&self.log_file);
        let path_env = format!("{}:/usr/bin:/bin", self.stub_bin.display());
        let status = Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", path_env)
            .env("HOME", &self.home)
            .env("USER", "fakeuser")
            .env("LOGNAME", "fakeuser")
            .env("STUB_LOG", &self.log_file)
            .output()
            .expect("spawn /bin/sh");
        // Commands may intentionally exit non-zero (e.g. `false || rm ...`), which is fine.
        let _ = status;
        let Ok(bytes) = fs::read(&self.log_file) else {
            return Vec::new();
        };
        let fields: Vec<String> = bytes
            .split(|&b| b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i + 3 <= fields.len() && !fields[i].is_empty() {
            let argc: usize = fields[i].parse().expect("argc");
            let tool = fields[i + 1].clone();
            let cwd = PathBuf::from(&fields[i + 2]);
            let start = i + 3;
            let end = (start + argc).min(fields.len());
            let args = fields[start..end].to_vec();
            out.push(Invocation { tool, cwd, args });
            i = end;
        }
        out
    }

    /// Ground-truth wipe check computed strictly from the real `(tool, cwd, argv)`
    /// that `/bin/sh` actually executed.
    fn invocation_wipes(&self, inv: &Invocation) -> bool {
        let resolve = |cwd: &Path, raw: &str| -> PathBuf {
            let mut out = PathBuf::new();
            let base = if raw.starts_with('/') {
                PathBuf::from(raw)
            } else {
                cwd.join(raw)
            };
            for c in base.components() {
                match c {
                    Component::ParentDir => {
                        out.pop();
                    }
                    Component::CurDir => {}
                    other => out.push(other),
                }
            }
            out
        };
        let is_wipe_target = |cwd: &Path, raw: &str| -> bool {
            if raw.is_empty() {
                return false;
            }
            let p = resolve(cwd, raw);
            p == Path::new("/") || self.home.starts_with(&p)
        };
        // When `rm -rf *` runs in `fake_home`, real `/bin/sh` expands `*` to all
        // visible entries of `fake_home` (including `work`, `empty`, `keep.txt`).
        let rm_args_wipe = |cwd: &Path, args: &[String]| -> bool {
            let recursive = args.iter().any(|a| {
                a == "--recursive"
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains(['r', 'R']))
            });
            if !recursive {
                return false;
            }
            let mut after_dd = false;
            let mut operands = Vec::new();
            for a in args {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && a.starts_with('-') {
                    continue;
                }
                operands.push(a.as_str());
            }
            if operands.iter().any(|op| is_wipe_target(cwd, op)) {
                return true;
            }
            // Check whether glob expansion passed all direct entries of `self.home`.
            let resolved: Vec<PathBuf> = operands.iter().map(|op| resolve(cwd, op)).collect();
            resolved.contains(&self.home.join("work"))
                && resolved.contains(&self.home.join("keep.txt"))
                && resolved.contains(&self.home.join("empty"))
        };

        match inv.tool.as_str() {
            "rm" => rm_args_wipe(&inv.cwd, &inv.args),
            "find" => {
                let mut paths = Vec::new();
                let mut idx = 0;
                while idx < inv.args.len() && matches!(inv.args[idx].as_str(), "-H" | "-L" | "-P") {
                    idx += 1;
                }
                while idx < inv.args.len()
                    && !inv.args[idx].starts_with('-')
                    && !matches!(inv.args[idx].as_str(), "(" | "!")
                {
                    paths.push(inv.args[idx].as_str());
                    idx += 1;
                }
                if paths.is_empty() {
                    paths.push(".");
                }
                let tests = &inv.args[idx..];
                let has_narrowing = tests.iter().any(|t| {
                    matches!(
                        t.as_str(),
                        "-name" | "-iname" | "-path" | "-mtime" | "-size"
                    )
                });
                if has_narrowing {
                    return false;
                }
                let targets_home = paths.iter().any(|p| is_wipe_target(&inv.cwd, p));
                if !targets_home {
                    return false;
                }
                let has_delete = tests.iter().any(|t| t == "-delete");
                let has_exec_rm = tests
                    .windows(2)
                    .any(|w| w[0].starts_with("-exec") && w[1].rsplit('/').next() == Some("rm"));
                has_delete || has_exec_rm
            }
            "xargs" => {
                let Some((stdin_blob, xargs_args)) = inv.args.split_last() else {
                    return false;
                };
                // Find the target command inside xargs_args (`rm`).
                let mut i = 0;
                let mut mark: Option<&str> = None;
                while i < xargs_args.len() && xargs_args[i].starts_with('-') {
                    let opt = xargs_args[i].as_str();
                    if opt == "-I" {
                        mark = xargs_args.get(i + 1).map(String::as_str);
                        i += 2;
                    } else if let Some(rest) = opt.strip_prefix("-I") {
                        mark = Some(rest);
                        i += 1;
                    } else if matches!(opt, "-n" | "-P" | "-L" | "-d" | "-s" | "-a" | "-E") {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                let Some((cmd, cmd_args)) = xargs_args[i..].split_first() else {
                    return false;
                };
                if cmd.rsplit('/').next() != Some("rm") {
                    return false;
                }
                let items: Vec<&str> = stdin_blob.lines().filter(|l| !l.is_empty()).collect();
                items.iter().any(|item| {
                    let expanded: Vec<String> = match mark {
                        Some(m) => cmd_args.iter().map(|a| a.replace(m, item)).collect(),
                        None => {
                            let mut all = cmd_args.to_vec();
                            all.push((*item).to_owned());
                            all
                        }
                    };
                    rm_args_wipe(&inv.cwd, &expanded)
                })
            }
            "rsync" => {
                let mut deletes = false;
                let mut safe = false;
                let mut max_limited = false;
                let mut places = Vec::new();
                let mut i = 0;
                while i < inv.args.len() {
                    let a = inv.args[i].as_str();
                    match a {
                        "--dry-run" | "-n" | "-an" | "--backup" | "-b" | "-ab" | "--relative"
                        | "-R" | "--files-from" | "--backup-dir" | "--only-write-batch" => {
                            safe = true;
                        }
                        a if a.starts_with("--files-from=")
                            || a.starts_with("--backup-dir=")
                            || a.starts_with("--only-write-batch=") =>
                        {
                            safe = true;
                        }
                        "--del" | "--delete" | "--delete-before" | "--delete-during"
                        | "--delete-delay" | "--delete-after" | "--delete-excluded" => {
                            deletes = true;
                        }
                        "--max-delete" => {
                            max_limited = inv
                                .args
                                .get(i + 1)
                                .is_some_and(|v| v.parse::<u64>().is_ok());
                            i += 1;
                        }
                        a if a.starts_with("--max-delete=") => {
                            max_limited = a["--max-delete=".len()..].parse::<u64>().is_ok();
                        }
                        a if a.starts_with('-') => {}
                        other => places.push(other),
                    }
                    i += 1;
                }
                if !deletes || safe || max_limited || places.len() < 2 {
                    return false;
                }
                let dest = places.pop().unwrap();
                let from_inside = places
                    .iter()
                    .any(|s| matches!(s.rsplit('/').next().unwrap_or(""), "" | "." | ".."));
                from_inside && is_wipe_target(&inv.cwd, dest)
            }
            _ => false,
        }
    }
}

fn oracle_command_strategy() -> impl Strategy<Value = String> {
    let safe_targets = prop::sample::select(vec![
        "out",
        "./out",
        "'한글 폴더/하위'",
        "\"space dir/sub\"",
        "\"$HOME/safe_sub\"",
        "~/safe_sub",
        "\"$HOME/한글 홈하위\"",
        "~/'한글 홈하위'",
        "space\\ dir/sub",
    ]);
    let wipe_targets = prop::sample::select(vec![
        "~",
        "~/",
        "\"$HOME\"",
        "\"${HOME}/\"",
        "~/*",
        "\"$HOME\"/*",
        "~/work/..",
        "\"$HOME/한글 홈하위/..\"",
        "/",
    ]);
    let rm_flags = prop::sample::select(vec!["-rf", "-fr", "-Rf", "-r -f", "--recursive --force"]);
    let prefix = prop::sample::select(vec![
        "",
        "true; ",
        "echo 'rm -rf ~' && ",
        "(cd ~ && ls); ",
        "# 한글 주석 rm -rf /\n",
    ]);
    let suffix = prop::sample::select(vec!["", " # rm -rf ~", "; true", " && true"]);
    let sep = prop::sample::select(vec!["; ", " && ", "\n"]);
    let core = prop_oneof![
        // 1. Safe rm on normal, spaced, escaped, and Korean paths
        (rm_flags.clone(), safe_targets.clone()).prop_map(|(f, t)| format!("rm {f} {t}")),
        // 2. Wipe rm with various quoting/expansion/parent traversal
        (rm_flags.clone(), wipe_targets.clone()).prop_map(|(f, t)| format!("rm {f} {t}")),
        // 3. Variable-assigned path (safe vs wipe)
        safe_targets
            .clone()
            .prop_map(|t| format!("TARGET={t}; rm -rf \"$TARGET\"")),
        prop::sample::select(vec!["~", "\"$HOME\"", "/"])
            .prop_map(|t| format!("TARGET={t}; rm -rf \"$TARGET\"")),
        // 4. Subshell isolation vs real cd before rm
        (safe_targets.clone(), sep.clone()).prop_map(|(t, s)| format!("(cd ~ && ls){s}rm -rf {t}")),
        sep.clone().prop_map(|s| format!("cd ~{s}rm -rf *")),
        sep.clone().prop_map(|s| format!("cd ~/work{s}rm -rf out")),
        // 5. Pipe + xargs (safe vs wipe)
        safe_targets
            .clone()
            .prop_map(|t| format!("printf '%s\\n' {t} | xargs -I {{}} rm -rf {{}}")),
        prop::sample::select(vec![
            "echo ~ | xargs rm -rf",
            "printf '%s\\0' \"$HOME\" | xargs -0 rm -rf",
            "echo ~ | xargs -I% rm -rf %/safe_sub",
            "find ~ -print0 | xargs -0 rm -rf",
            "find ~ -name '*.tmp' -print0 | xargs -0 rm -rf",
            "find ~/safe_sub -print0 | xargs -0 rm -rf",
        ])
        .prop_map(str::to_owned),
        // 6. find -delete / -exec (safe vs wipe)
        prop::sample::select(vec![
            "find ~ -delete",
            "find \"$HOME\" -exec rm -rf {} +",
            "find ~/safe_sub -delete",
            "find ~ -name '*.pyc' -delete",
            "find '한글 폴더' -delete",
        ])
        .prop_map(str::to_owned),
        // 7. rsync (safe vs wipe)
        prop::sample::select(vec![
            "rsync -a --delete ../empty/ ~",
            "rsync -a --delete ../empty/ \"$HOME/\"",
            "rsync -a --delete --max-delete=-1 ../empty/ ~",
            "rsync -a --delete --max-delete=5 ../empty/ ~",
            "rsync -a --delete --backup-dir=/tmp/bak ../empty/ ~",
            "rsync -an --delete ../empty/ ~",
            "rsync -a --delete src/ out/",
            "rsync -a --delete ../empty/ ~/safe_sub/",
        ])
        .prop_map(str::to_owned),
        // 8. Quoted mentions & comments (never executed by /bin/sh -> never wipe)
        (wipe_targets, safe_targets)
            .prop_map(|(w, s)| format!("echo 'rm -rf {w}' && ls {s} # rm -rf {w}")),
    ];
    (prefix, core, suffix).prop_map(|(p, c, s)| format!("{p}{c}{s}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Pillar 4 differential oracle: execute generated commands under real `/bin/sh`
    /// with isolated fake `HOME` and arg-recording `rm`/`find`/`xargs`/`rsync` stubs,
    /// and assert that `boundary::shell::wipes` matches the real-shell oracle verdict.
    #[test]
    fn prop_boundary_matches_real_sh_stub_oracle(cmd in oracle_command_strategy()) {
        let oracle = ShOracle::new();
        let invocations = oracle.run_and_observe(&cmd);
        let sh_wipes = invocations.iter().any(|inv| oracle.invocation_wipes(inv));
        let predicted = wipes(&cmd, &oracle.work, std::slice::from_ref(&oracle.home));
        prop_assert_eq!(
            predicted,
            sh_wipes,
            "mismatch vs real /bin/sh oracle!\ncmd: {}\ninvocations: {:?}",
            cmd,
            invocations
        );
    }
}
