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
        // A script that works in folders of its own.
        "D=~/.cache/tool; rm -rf \"$D\"",
        "D=~; D=$(mktemp -d); rm -rf \"$D\"/*",
        "export HOME=$(mktemp -d) && cargo test; rm -rf \"$HOME\"",
        "HOME=/tmp/fresh; rm -rf ~",
        "(D=~; ls $D); rm -rf $D/x",
        "OUT=; . ./env.sh; rm -rf \"$OUT/\"*",
        "D=~; rm -rf \"${D##*/}\"",
        "trap 'rm -rf \"$D\"' EXIT; D=$(mktemp -d)",
        "for d in ~/*/; do rm -rf \"$d/node_modules\"; done",
        "D=~; for D in a b; do rm -rf \"$D\"; done",
        "D='~/*'; rm -rf \"$D\"",
        "D=~; D+=/.cache/tool; rm -rf \"$D\"",
        "D=~; export D+=/.cache/tool; rm -rf \"$D\"",
        "D=~; printf -v D '%s/x' /tmp; rm -rf \"$D\"",
        "D=~; mapfile -t D < list; rm -rf \"$D\"",
        // Something else can have changed the value.
        "D=~; . ./env.sh; rm -rf \"$D\"",
        "D=/tmp/x; use_home() { D=~; }; rm -rf \"$D\"",
        "use_home() { D=~; }; rm -rf \"$D\"",
        "REPLY=~; read -r <<< /tmp/x; rm -rf \"$REPLY\"",
        "D=~; let D=3; rm -rf \"$D\"",
        "D=~; ((D=3)); rm -rf \"$D\"",
        "D=~; [ -z \"$1\" ] || D=$1; rm -rf \"$D\"",
        "D=~; source config.sh && rm -rf \"$D\"/*",
        "HOME=/tmp/fresh; . ./env.sh; rm -rf ~",
        "D=~; eval \"$(cat config)\"; rm -rf \"$D\"",
        "D=~; export $(cat .env | xargs); rm -rf \"$D\"",
        "pick() { D=/tmp/x; }\nD=~\npick\nrm -rf \"$D\"",
        "function pick { D=/tmp/x; }; D=~; pick a; rm -rf \"$D\"",
        // A shell of its own does not get what was not exported.
        "D=~; sh -c 'rm -rf \"$D\"'",
        "D=~; export -n D; sh -c 'rm -rf \"$D\"'",
        "D=~; declare E=1; echo 'rm -rf \"$D\"/*' | sh",
        "D=~; bash <<'EOF'\nrm -rf \"$D\"/*\nEOF",
        "export D=~; D=/tmp/x sh -c 'rm -rf \"$D\"'",
        "env HOME=/tmp/fresh sh -c 'rm -rf ~'",
        "export D=~; env -u D sh -c 'rm -rf \"${D:-/tmp/x}\"'",
        "export D=~; env --unset=D sh -c 'rm -rf \"$D\"'",
        "export D=~; env -uD sh -c 'rm -rf \"$D\"'",
        "export D=~; env -i PATH=/bin sh -c 'rm -rf \"$D\"'",
        "export D=~; sudo sh -c 'rm -rf \"$D\"'",
        "export D=~; su - app -c 'rm -rf \"$D\"'",
        "rm -rf ~/{.cache,tmp}/x out/{a,b}",
        "rm -rf '~/{a,}'",
        "rm -rf ~/projects/*/target ~/.cache/* ~/.npm/_*",
        "rm -rf ~/.cach*",
        "rm -rf ~nobody-here/x",
        "rm -rf \"/tmp/$USER\" /tmp/$(whoami)/x",
        "rm -rf \"$PWD\"/target",
        "find ~ -maxdepth 1 -type f -delete",
        "find ~ -maxdepth 1 -name '*.log' -exec rm -rf {} +",
        "find ~ -type d -name node_modules -prune -exec rm -rf {} +",
        "find ~ ! -user me -exec rm -rf {} +",
        "find -name '*.o' -delete",
        "find . -maxdepth 1 -mtime +3 | xargs rm -rf",
        "find ~ -name '*.pyc' -print0 | xargs -0 rm -f",
        "find ~ -type f | grep cache | xargs rm -f",
        "find ~ -type f | wc -l; ls | xargs rm -f",
        "find ~ -type f || rm -rf out",
        "find ~ -type l -print0 | xargs -0 rm -f",
        "find ~ -mindepth 2 -type f -print0 | xargs -0 rm -f",
        "find ~ -xdev -type l -delete",
        "find ~ -type s,p -exec rm -rf {} +",
        "find ~ -type d -delete",
        "find ~ -maxdepth 1 ! -type d -delete",
        "HOME=/tmp/fresh sh -c 'rm -rf \"$HOME\"'",
        "echo ~ | xargs ls",
        "echo ~; ls | xargs rm -rf",
        "(echo ~); ls |\n  xargs rm -rf",
        "(echo ~)\nxargs rm -rf < list",
        "echo 'rm -rf ~' | tee clean.sh",
        "echo 'rm -rf ~' >> notes; sh build.sh",
        "sh build.sh <<'EOF'\nrm -rf ~\nEOF",
        "bash -n <<'EOF'\nrm -rf ~\nEOF",
        "echo 'rm -rf ~' | sh -n",
        "bash -o noexec -c 'rm -rf ~'",
        "printf '%s/.cache/tool\\n' \"$HOME\" | xargs rm -rf",
        "printf '%s/%s\\n' ~ .cache ~ .npm | xargs rm -rf",
        "printf '%q\\n' ~ | xargs rm -rf",
        "echo ~ | xargs -I{} rm -rf {}/.cache/tool",
        "echo ~ | xargs --replace={} rm -rf {}/.cache/tool",
        "echo ~ | xargs --replace rm -rf {}/.cache/tool",
        "echo ~ | xargs -i rm -rf {}/.cache/tool",
        "echo ~ | xargs -0I % rm -rf %/.cache/tool",
        "find ~ -maxdepth 1 -type d | xargs -I % rm -rf %/node_modules",
        "find ~ -type d -exec rm -rf {}/node_modules \\;",
        "ssh box 'rm -rf ~/old'",
        "$(which rm) -rf out",
        "$(which cargo) clean && $(command -v ls) ~",
        "ls $(which rm) ~",
        "$(which rm -rf) ~",
        "echo '$(which rm) -rf ~'",
        "rsync -a src/ ~/backup/",
        "rsync -a --delete src/ ~/backup/src/",
        "rsync -a --delete ~/ /mnt/backup/",
        "rsync -a dotfiles/ ~",
        "rsync -a --delete src/ out/ 2>&1",
        // These numbers name a folder.
        "rsync -a --delete ~/ 2",
        "rsync -a --delete empty/ 2 >&1",
        "rsync -a --delete empty/ '2'>log",
        "rsync -a --delete empty/ ~/2>log",
        // Only `~/photos` is brought in step.
        "rsync -a --delete photos ~",
        "rsync -a --delete ~/work/a ~/work/b /mnt/usb/",
        "rsync -an --delete backup/ ~",
        "rsync -a --delete --max-delete=0 backup/ ~",
        "rsync -a --delete --max-delete 20 backup/ ~",
        "rsync -a --delete --dry-run backup/ ~/",
        "rsync -a --delete --include='.config/***' --exclude='*' dotfiles/ ~",
        "rsync -a --delete --include '.config/***' --exclude '*' dotfiles/ ~",
        "rsync -a --delete -f '+ /.config/***' -f '- *' dotfiles/ ~",
        "rsync -a --delete --filter='P *' dotfiles/ ~",
        "rsync -a --delete --files-from=list dotfiles/ ~",
        "rsync -ab --delete dotfiles/ ~",
        "rsync -a --delete --backup-dir=/tmp/saved dotfiles/ ~",
        "rsync -a --delete --backup-dir /tmp/saved dotfiles/ ~",
        "rsync -a --delete backup/ box:~/",
        "rsync -a --delete -e ssh box:~/ out/",
        "rsync -aR --delete src/ ~",
        "rsync -a --delete --exclude ~ src/ out/",
        "git stash show 'stash@{0}' && git diff HEAD~ HEAD~2",
        "timeout -s KILL 5 cargo test",
    ] {
        assert_eq!(shell(&workspace, command), None, "{command}");
    }
}

#[test]
fn wiping_the_computer_or_the_home_folder_asks() {
    let (_temp, workspace) = scene();
    let home = workspace.homes[0].display();
    let user = workspace.homes[0].file_name().unwrap().to_str().unwrap();
    let above = workspace.homes[0].parent().unwrap().display();
    let above = above.to_string();
    let above = above.trim_end_matches('/');
    let named = [
        format!("rm -rf {home}"),
        format!("rm -rf '{home}/'"),
        format!("rm -rf {home}/*"),
        format!("rm -rf {home}/.."),
        format!("rm -rf ~{}", user),
        format!("rm -rf ~{}/*", user),
        format!("rm -rf {above}/$USER"),
        format!("rm -rf {above}/$(whoami)/"),
        format!("rm -rf {above}/{}*", &user[..1]),
        format!("D={home}; rm -rf $D"),
        format!("bash <<EOF\nrm -rf {home}\nEOF"),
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
        "find ~ -type f,l -delete",
        "find ~ ! -type d -delete",
        "find ~ -type d -print0 | xargs -0 rm -rf",
        "LANG=C sh -c 'rm -rf ~'",
        "rm -fr ~",
        "rm -Rf ${HOME}",
        "rm -rf ${HOME}/",
        "rm -rf \"${HOME:?}\"/*",
        "rm -rf $HOME/.",
        "rm --recurs --force ~",
        "rm ~ -rf",
        "\\rm -rf ~",
        "rm -rf ~/{*,.*}",
        "rm -rf ~/{.,}*",
        "rm -rf ~/.[!.]* ~/..?*",
        "rm -rf ~/?*",
        "rm -rf $HOME*",
        "rm -rf ~ &",
        "rm -rf out;rm -rf ~;ls",
        "false || rm -rf ~",
        "sudo -E -- rm -rf ~",
        "sudo -n sh -ce 'rm -rf ~'",
        "timeout -s KILL 5 rm -rf ~",
        "nice -n 10 rm -rf ~",
        "busybox rm -rf ~",
        "cd; rm -rf -- *",
        "cd ~ && rm -rf \"$PWD\"",
        "cd ~ && rm -rf $(pwd)/*",
        "cd ~/Documents/..; rm -rf ./",
        "cd \"$HOME\" || exit; rm -rf *",
        "D=~; rm -rf \"$D\"",
        "D=$HOME\nrm -rf \"${D}\"/*",
        "export D=\"$HOME/\"; rm -rf ${D%/}",
        "D=~/*; rm -rf $D",
        "D=~; (rm -rf \"$D\")",
        ". ./env.sh; D=~; cargo build; rm -rf \"$D\"",
        "D=~; . ./env.sh; rm -rf ~",
        "D=~; (. ./env.sh); rm -rf \"$D\"",
        "clean() { rm -rf ~; }; clean",
        "D=~; eval 'rm -rf \"$D\"'",
        "DIR=~; D=/tmp/x; ls \"$D\"; rm -rf \"${DIR}\"",
        "D=~; sh -c \"rm -rf $D\"",
        "D=~\nbash <<EOF\nrm -rf \"$D\"\nEOF",
        "HERE=~; cd $HERE && rm -rf *",
        "trap 'rm -rf ~' EXIT",
        "find ~ -delete",
        "find \"$HOME\" -delete",
        "find ~/ -mindepth 1 -delete",
        "cd ~ && find -delete",
        "cd ~ && find . -type f -delete",
        "find ~ -mindepth 1 -maxdepth 1 -exec rm -rf {} +",
        "find ~ -exec sudo rm -rf {} +",
        "find ~ -print0 | xargs -0 rm -rf",
        "find ~ -type f | xargs rm -f",
        "find ~ -maxdepth 1 | xargs -I {} rm -rf {}",
        "echo ~ | xargs rm -rf",
        "echo 'rm -rf ~' | sh",
        "printf '%s\\n' ~/old ~ | xargs rm -rf",
        "find ~ -print0 |\n  xargs -0 rm -rf",
        "find ~ -mindepth 1 -type f | xargs rm -f",
        "find ~ -mindepth 2 -type f -delete",
        "(cd /tmp; echo ~) | xargs rm -rf",
        "echo ~ | (xargs rm -rf)",
        "printf '%s\\0' \"$HOME\" | xargs -0 rm -rf",
        "printf 'cd /tmp\\nrm -rf %s\\n' ~ | sh",
        "echo ~ | xargs -I% rm -rf %/",
        "echo ~ | xargs --replace=% rm -rf %",
        "echo ~ | xargs -i rm -rf {}",
        "find ~ -print0 | xargs -0I{} rm -rf {}",
        "sudo bash -s <<'EOF'\nset -e\nrm -rf ~\nEOF",
        "$(which rm) -rf ~",
        "\"$(which rm)\" -rf ~/*",
        "`which rm` -rf $HOME",
        "$(command -v rm) -rf /",
        "sudo $(which rm) -rf ~",
        "$(which sudo) rm -rf ~",
        "RM=$(which rm); $RM -rf ~",
        "find ~ -exec $(which rm) -rf {} +",
        "find ~ -print0 | xargs -0 $(which rm) -rf",
        "rsync -a --delete empty/ ~",
        "rsync -a --delete empty/ ~/",
        "rsync -a --delete empty/ ~/ 2>&1",
        "rsync -a --delete empty/ ~/ 2>/dev/null",
        "rsync -a --delete empty/ ~/ >log 2>&1",
        "rsync -a --delete empty/ ~/ 1>log 2>>errors",
        "rsync -a --delete empty/ ~/ 0</dev/null",
        "rsync -a --delete empty/ ~/ 2>&1 | tail -3",
        "2>&1 rsync -a --delete empty/ ~/",
        "rsync -a --delete empty/ 2>&1 ~/",
        "rsync -a --delete --max-delete=-1 empty/ ~",
        "rsync --delete -av ./ \"$HOME\"",
        "rsync -a --delete --exclude=.cache empty/ ~",
        "rsync -a --delete-excluded --exclude='*' empty/ ~",
        "rsync -a --delete-after . ~",
        "rsync -a --del empty/ / --exclude /proc",
        "rsync -ave ssh --delete box:old/ ~/",
        "cd ~ && rsync -r --delete /tmp/empty/ .",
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
        }
    }
    let hook = |tool, args| workspace.crossing(&call(tool, &args));
    let path = ".git/hooks/pre-commit";
    let write = json!({"path": path, "content": "x"});
    assert_eq!(hook("write", write), None);
    assert_eq!(hook("read", json!({"path": path})), None);
    assert_eq!(hook("web_search", json!({"query": "a"})), None);
    // A child is judged by its own calls. Engines and external tools are open.
    assert_eq!(hook("delegate", json!({"name": "a", "task": "b"})), None);
    assert_eq!(hook("remember", json!({"quote": "a"})), None);
    let send = json!({"name": "post__send", "arguments": {}});
    assert_eq!(hook(crate::external::CALL, send.clone()), None);
    // Only the outward acts that the product named ask, and the floor stays.
    let named = workspace
        .clone()
        .with_asking(&["post__send", "correct", "read"]);
    let asks = |tool, args| named.crossing(&call(tool, &args));
    assert_eq!(asks(crate::external::CALL, send), Some(Named));
    assert_eq!(asks("correct", json!({"quote": "a"})), Some(Named));
    assert_eq!(asks("remember", json!({"quote": "a"})), None);
    assert_eq!(asks("read", json!({"path": "a"})), None);
    assert_eq!(shell(&named, "git push"), None);
    assert_eq!(shell(&named, "rm -rf ~"), Some(Wipe));
}
