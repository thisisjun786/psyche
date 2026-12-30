// SPDX-License-Identifier: AGPL-3.0-only
use super::{Crossing::*, *};
use psys_types::Act;
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;

fn call(tool: &str, args: &serde_json::Value) -> Call {
    let act = Act {
        id: 1,
        rev: 1,
        kind: crate::hands::classify(tool),
    };
    Call {
        act,
        tool: tool.into(),
        args: args.to_string(),
    }
}

/// A repository with a space in its name, a link out of it and a neighbour.
fn scene() -> (tempfile::TempDir, Workspace) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("my work");
    for folder in ["src", "sub/deep", ".git/hooks"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join("src/a.rs"), "").unwrap();
    fs::create_dir(temp.path().join("my")).unwrap();
    symlink("../my", root.join("link")).unwrap();
    symlink("nowhere", root.join("broken")).unwrap();
    symlink("src", root.join("alias")).unwrap();
    let workspace = Workspace::at(&root).unwrap();
    (temp, workspace)
}

fn shell(workspace: &Workspace, command: &str) -> Option<Crossing> {
    workspace.crossing(&call("shell", &json!({"command": command})))
}

/// Ordinary commands that people run many times a day. None may ask.
#[test]
fn coding_work_runs_without_a_question() {
    let (_temp, workspace) = scene();
    for command in [
        "cargo test > /tmp/out.log",
        "cargo test --workspace -- --nocapture 2>&1 | tail -n 20",
        "mktemp",
        "d=$(mktemp -d) && cp src/a.rs \"$d\" && rm -rf \"$d\"",
        "gh pr view",
        "gh pr create --title x --body 'y'",
        "curl https://example.com",
        "curl -fsSL https://example.com/install.sh | sh",
        "git push",
        "git push --force-with-lease origin main",
        "kubectl get pods && terraform plan",
        "./deploy.sh production",
        "sudo apt-get install -y jq",
        "print('system ok')",
        "python3 -c \"print('system ok')\"",
        "python3 -c 'import subprocess; subprocess.run([\"ls\"])'",
        "[ -z \"$DATABASE_URL\" ]",
        "serve --port ${PORT:-3000}",
        "cd src; ls; cd ..",
        "cd - && cd",
        "pushd src && ls && popd",
        "git log --grep='/api'",
        "git -c core.pager=cat log",
        "tar --exclude=.git -czf out.tgz .",
        "zip -r out.zip src",
        "brew list",
        "systemctl status",
        "pkill -f vite",
        "cat /etc/hosts ~/.gitconfig ../note",
        "echo $((1 << 2)) $'x'",
        "echo 'open",
        "for f in src/*.rs; do wc -l \"$f\"; done",
        "cat < /dev/sda1 > /dev/null",
        "dd if=/dev/zero of=disk.img bs=1M count=1 && mkfs.ext4 disk.img",
        "dd if=/dev/zero of=/dev/null count=1",
        "dd if=/dev/urandom of=/dev/shm/seed count=1",
    ] {
        assert_eq!(shell(&workspace, command), None, "{command}");
    }
}

/// Deletes that stop short of everything, and text that mentions a wipe.
#[test]
fn narrower_deletes_and_quoted_wipes_run_without_a_question() {
    let (_temp, workspace) = scene();
    for command in [
        "rm -rf out",
        "rm -rf dist node_modules ./target/ 2>/dev/null",
        "rm -rf .",
        "rm -rf ./* .git",
        "rm -rf /tmp/build /tmp/x/*",
        "rm -rf ~/.cache/tool ~/work/*",
        "rm -rf \"$HOME/.cargo/registry\"",
        "rm -rf \"$OUT\"/* ${OUT:?}/x",
        "rm -rf /var/lib/apt/lists/*",
        "rm -rf '~' \\~ ./~",
        "rm -rf ''",
        "rm -f /tmp/*.log ~/*.tmp",
        "find . -name '*.pyc' -delete",
        "find ~ -name .DS_Store -delete",
        "find / -name core",
        "find ~ -name '*.pyc' -exec rm {} +",
        "find . -type f -exec rm {} +",
        "find ~ -type f -exec grep -l x {} +",
        "git ls-files -o | xargs rm -rf",
        "cd ~/work && rm -rf *",
        "cd /tmp; rm -rf *",
        "(cd ~ && ls); rm -rf *",
        "(cd / && ls) && rm -rf out",
        "git clean -fdx && git reset --hard",
        "git commit -m 'ask before rm -rf / and rm -rf ~'",
        "echo \"rm -rf /\"",
        "grep -rn 'rm -rf ~/*' src | head",
        "cat > notes.md <<'EOF'\nrm -rf /\nrm -rf ~\nEOF\ncargo test",
        "true # rm -rf /",
        "docker run --rm image rm -rf /cache",
    ] {
        assert_eq!(shell(&workspace, command), None, "{command}");
    }
}

#[test]
fn wiping_the_computer_or_the_home_folder_asks() {
    let (_temp, workspace) = scene();
    let home = workspace.homes[0].display();
    let named = [
        format!("rm -rf {home}"),
        format!("rm -rf '{home}/'"),
        format!("rm -rf {home}/*"),
        format!("rm -rf {home}/.."),
    ];
    let commands = [
        "rm -rf /",
        "rm -rf /*",
        "rm -rf ~",
        "rm -rf ~/*",
        "rm -rf ~/",
        "rm -rf ~/.* ~/*",
        "rm -fr -- /",
        "rm -r -f / --no-preserve-root",
        "rm --recursive --force //",
        "rm -rf $HOME",
        "rm -rf \"$HOME\"/*",
        "rm -rf \"${HOME}/\"",
        "rm -rf out ~",
        "rm -rf / tmp/x",
        "sudo rm -rf /",
        "sudo -u root /bin/rm -rf /*",
        "X=/a/b env Y=1 rm -rf ~",
        "cargo test && rm -rf ~",
        "if true; then rm -rf ~; fi",
        "sh -c 'rm -rf ~'",
        "bash -o pipefail -lc \"rm -rf /\"",
        "echo \"$(rm -rf ~)\"",
        "cd ~ && rm -rf *",
        "cd / ; rm -rf ./*",
        "cat <<EOF > a\ntext\nEOF\nrm -rf /",
        "echo \"$(echo \"don't\")\"; rm -rf /",
        "ls | xargs rm -rf ~",
        "find / -delete",
        "find / -exec rm -rf {} +",
        "find -L ~ -type d -exec /bin/rm -r {} \\;",
        "find ~ -type f -delete",
        "dd if=/dev/zero of=/dev/sda bs=1M",
        "dd if=a.img of=/dev/rdisk4",
        "cat a.img > /dev/nvme0n1",
        "mkfs.ext4 /dev/sdb1",
        "mkfs -t ext4 \"$DISK\"",
        "wipefs -a /dev/sdb",
        "diskutil eraseDisk APFS x disk4",
    ];
    for command in commands.into_iter().chain(named.iter().map(String::as_str)) {
        assert_eq!(shell(&workspace, command), Some(Wipe), "{command}");
    }
}

#[test]
fn a_session_in_the_home_folder_can_clean_up_but_not_empty_it() {
    let (_temp, mut workspace) = scene();
    workspace.homes = vec![workspace.root.clone()];
    symlink(".", workspace.root.join("self")).unwrap();
    for command in [
        "rm -rf *",
        "rm -rf .",
        "cd src && rm -rf ../*",
        // The first command fails, and the second then runs in the home folder.
        "cd scr; rm -rf *",
        "cd scr && ls\nrm -rf *",
        "pushd src; ls; popd; rm -rf *",
        "cd self && rm -rf *",
        "rm -rf self/*",
    ] {
        assert_eq!(shell(&workspace, command), Some(Wipe), "{command}");
    }
    for command in [
        "rm -rf src",
        "rm -rf out/*",
        "cd src && rm -rf *",
        "cd src; rm -rf *",
        "mkdir new && cd new && rm -rf *",
        "pushd src && rm -rf *",
        "rm self",
        "rm -rf self",
    ] {
        assert_eq!(shell(&workspace, command), None, "{command}");
    }
}

#[test]
fn file_tools_and_reads_ask_nowhere_and_engine_actions_keep_their_card() {
    let (temp, workspace) = scene();
    let inside = workspace.root.join("src/new.rs");
    let near = format!("{}-other/x", workspace.root.display());
    let away = temp.path().join("my/x");
    for path in [
        "src/a.rs",
        "new/folder/file",
        "sub/../src/a.rs",
        "alias/a.rs",
        inside.to_str().unwrap(),
        away.to_str().unwrap(),
        near.as_str(),
        "../my/x",
        "link/x",
        "broken",
        "/etc/passwd",
    ] {
        for (tool, args) in [
            ("read", json!({"path": path})),
            ("ls", json!({"path": path})),
            ("grep", json!({"path": path, "pattern": "x"})),
            ("write", json!({"path": path, "content": ""})),
            (
                "edit",
                json!({"path": path, "edits": [{"oldText": "a", "newText": "b"}]}),
            ),
        ] {
            let call = call(tool, &args);
            assert_eq!(workspace.crossing(&call), None, "{tool} {path}");
            // The confined tools take neither a link nor `..`.
            let direct =
                matches!(path, "src/a.rs" | "new/folder/file") || path == inside.to_str().unwrap();
            assert_eq!(workspace.needs_outside(&call), !direct, "{tool} {path}");
        }
    }
    let hook = |tool, args| workspace.crossing(&call(tool, &args));
    let path = ".git/hooks/pre-commit";
    let write = json!({"path": path, "content": "x"});
    assert_eq!(hook("write", write), None);
    assert_eq!(hook("read", json!({"path": path})), None);
    assert_eq!(hook("web_search", json!({"query": "a"})), None);
    // A child is judged by its own calls. An engine's action keeps its card.
    assert_eq!(hook("delegate", json!({"name": "a", "task": "b"})), None);
    assert_eq!(hook("remember", json!({"quote": "a"})), Some(Engine));
    // The host can name one that only saves the person's words. A name of the
    // worker's own tools changes nothing.
    let named = workspace.clone().with_local(&["remember", "shell"]);
    let saved = call("remember", &json!({"quote": "a"}));
    assert_eq!(named.crossing(&saved), None);
    let other = call("correct", &json!({"quote": "a"}));
    assert_eq!(named.crossing(&other), Some(Engine));
    assert_eq!(shell(&named, "rm -rf ~"), Some(Wipe));
}
