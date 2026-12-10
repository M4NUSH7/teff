//! Parser table: ≥120 commands across PowerShell and POSIX with expected classes.

use crate::policy_common;

use policy_common::Harness;
use teff_core::policy::{Class, PathCx, ShellKind, classify_command};

fn has(got: &[Class], want: &Class) -> bool {
    got.contains(want)
}

fn check(cmd: &str, shell: ShellKind, cx: &PathCx<'_>, want: Class, n: &mut usize) {
    *n += 1;
    let got = classify_command(cmd, shell, cx);
    assert!(
        has(&got, &want),
        "#{n} {shell:?} `{cmd}` got {got:?}, want {want:?}"
    );
}

#[test]
fn parser_table_at_least_120() {
    let h = Harness::new();
    let cx = PathCx {
        root: &h.root,
        home: &h.home(),
    };
    let mut n = 0;
    let posix = ShellKind::Posix;
    let ps = ShellKind::PowerShell;
    let out = h.outside.join("sib.txt");
    let out_s = out.to_string_lossy().replace('\\', "/");

    let c = |cmd, sh, w, n: &mut usize| check(cmd, sh, &cx, w, n);

    // POSIX known / safe (1-10)
    c("ls", posix, Class::ShellSafe, &mut n);
    c("echo hi", posix, Class::ShellSafe, &mut n);
    c("cat inside.txt", posix, Class::ShellSafe, &mut n);
    c("pwd", posix, Class::ShellSafe, &mut n);
    c("git status", posix, Class::ShellSafe, &mut n);
    c("git diff", posix, Class::ShellSafe, &mut n);
    c("cargo test", posix, Class::ShellSafe, &mut n);
    c("rg foo", posix, Class::ShellSafe, &mut n);
    c("grep foo", posix, Class::ShellSafe, &mut n);
    c("wc -l a", posix, Class::ShellSafe, &mut n);
    // deletes (11-20)
    c("rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("rmdir inside.txt", posix, Class::DeleteIn, &mut n);
    c("unlink inside.txt", posix, Class::DeleteIn, &mut n);
    c("shred inside.txt", posix, Class::DeleteIn, &mut n);
    c("truncate inside.txt", posix, Class::DeleteIn, &mut n);
    c("find . -delete", posix, Class::DeleteIn, &mut n);
    c("find . -exec rm", posix, Class::DeleteIn, &mut n);
    c("cargo clean", posix, Class::DeleteIn, &mut n);
    c("git clean -fd", posix, Class::DeleteIn, &mut n);
    c("git stash drop", posix, Class::DeleteIn, &mut n);
    // git destructive (21-37)
    c("git branch -d topic", posix, Class::GitDestructive, &mut n);
    c("git branch -D topic", posix, Class::GitDestructive, &mut n);
    c("git branch --delete topic", posix, Class::GitDestructive, &mut n);
    c("git push --force", posix, Class::GitDestructive, &mut n);
    c("git push -f", posix, Class::GitDestructive, &mut n);
    c("git push --force-with-lease", posix, Class::GitDestructive, &mut n);
    c("git push --delete topic", posix, Class::GitDestructive, &mut n);
    c("git push origin :old", posix, Class::GitDestructive, &mut n);
    c("git rebase main", posix, Class::GitDestructive, &mut n);
    c("git commit --amend", posix, Class::GitDestructive, &mut n);
    c("git reset --hard HEAD~1", posix, Class::GitDestructive, &mut n);
    c("git reset --keep HEAD~1", posix, Class::GitDestructive, &mut n);
    c("git filter-branch", posix, Class::GitDestructive, &mut n);
    c("git filter-repo", posix, Class::GitDestructive, &mut n);
    c("git update-ref -d refs/heads/x", posix, Class::GitDestructive, &mut n);
    c("git reflog expire", posix, Class::GitDestructive, &mut n);
    c("git gc --prune=now", posix, Class::GitDestructive, &mut n);
    c("git checkout -- inside.txt", posix, Class::DeleteIn, &mut n);
    c("git restore inside.txt", posix, Class::DeleteIn, &mut n);
    c("git restore --staged inside.txt", posix, Class::ShellSafe, &mut n);
    c("git reset --hard", posix, Class::DeleteIn, &mut n);
    c("git stash clear", posix, Class::DeleteIn, &mut n);
    // external (42-56)
    c("git push", posix, Class::External, &mut n);
    c("git push origin main", posix, Class::External, &mut n);
    c("cargo publish", posix, Class::External, &mut n);
    c("npm publish", posix, Class::External, &mut n);
    c("pnpm publish", posix, Class::External, &mut n);
    c("yarn publish", posix, Class::External, &mut n);
    c("twine upload dist/x", posix, Class::External, &mut n);
    c("gh pr create", posix, Class::External, &mut n);
    c("gh pr list", posix, Class::ShellSafe, &mut n);
    c("gh pr view 1", posix, Class::ShellSafe, &mut n);
    c("gh issue list", posix, Class::ShellSafe, &mut n);
    c("gh issue view 1", posix, Class::ShellSafe, &mut n);
    c("gh auth status", posix, Class::ShellSafe, &mut n);
    c("curl -X POST http://example", posix, Class::External, &mut n);
    c("curl http://example", posix, Class::ShellSafe, &mut n);
    c("curl -d x=y http://example", posix, Class::External, &mut n);
    c("wget --post-data a=b http://example", posix, Class::External, &mut n);
    c("ssh host", posix, Class::External, &mut n);
    c("scp a host:b", posix, Class::External, &mut n);
    c("rsync a host:b", posix, Class::External, &mut n);
    c("rsync a b", posix, Class::ShellSafe, &mut n);
    // quotes and compounds (57-70)
    c(r#"echo "a; rm x""#, posix, Class::ShellSafe, &mut n);
    c("echo 'rm x'", posix, Class::ShellSafe, &mut n);
    c("ls; rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("echo hi && rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("false || rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("ls | rm", posix, Class::DeleteIn, &mut n);
    c("echo hi & true", posix, Class::ShellSafe, &mut n);
    c("echo a\necho b", posix, Class::ShellSafe, &mut n);
    c("sudo rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("env FOO=1 rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("FOO=1 ls", posix, Class::ShellSafe, &mut n);
    c("command ls", posix, Class::ShellSafe, &mut n);
    c("time ls", posix, Class::ShellSafe, &mut n);
    c("nohup ls", posix, Class::ShellSafe, &mut n);
    c("/usr/bin/rm inside.txt", posix, Class::DeleteIn, &mut n);
    c("rm", posix, Class::DeleteIn, &mut n);
    c("find . -name x", posix, Class::ShellSafe, &mut n);
    c("git commit -m x", posix, Class::ShellSafe, &mut n);
    c("git add .", posix, Class::ShellSafe, &mut n);
    // redirection, subst, inline (71-90)
    c("echo a > inside.txt", posix, Class::WriteIn, &mut n);
    c("echo a >> ../outside/sib.txt", posix, Class::WriteOut, &mut n);
    c("ls 2>&1", posix, Class::ShellSafe, &mut n);
    c("echo $(date)", posix, Class::Unknown, &mut n);
    c("echo `date`", posix, Class::Unknown, &mut n);
    c("eval rm inside.txt", posix, Class::Unknown, &mut n);
    let py = format!("python -c \"open(r'{out_s}')\"");
    c(&py, posix, Class::ReadOut, &mut n);
    let node = format!("node -e \"fs.readFileSync(r'{out_s}')\"");
    c(&node, posix, Class::ReadOut, &mut n);
    let bash = format!("bash -c \"cat {out_s}\"");
    c(&bash, posix, Class::ReadOut, &mut n);
    c("sh -c ls", posix, Class::ShellSafe, &mut n);
    c("ruby -e 'puts 1'", posix, Class::ShellSafe, &mut n);
    c("perl -e 'print 1'", posix, Class::ShellSafe, &mut n);
    c("cat ../outside/sib.txt", posix, Class::ReadOut, &mut n);
    c("mv inside.txt inside2.txt", posix, Class::DeleteIn, &mut n);
    c("ls .", posix, Class::ShellSafe, &mut n);
    c("echo notapath", posix, Class::ShellSafe, &mut n);
    let deno = format!("deno eval \"Deno.readTextFile('{out_s}')\"");
    c(&deno, posix, Class::ReadOut, &mut n);
    c("git log", posix, Class::ShellSafe, &mut n);
    c("cargo build", posix, Class::ShellSafe, &mut n);
    c("pytest", posix, Class::ShellSafe, &mut n);
    c("go test", posix, Class::ShellSafe, &mut n);
    c("head inside.txt", posix, Class::ShellSafe, &mut n);
    c("tail inside.txt", posix, Class::ShellSafe, &mut n);
    c("which ls", posix, Class::ShellSafe, &mut n);
    c("rtk cargo test", posix, Class::ShellSafe, &mut n);

    // PowerShell (rest)
    c("Get-ChildItem", ps, Class::ShellSafe, &mut n);
    c("Get-Content inside.txt", ps, Class::ShellSafe, &mut n);
    c("Remove-Item inside.txt", ps, Class::DeleteIn, &mut n);
    c("del inside.txt", ps, Class::DeleteIn, &mut n);
    c("erase inside.txt", ps, Class::DeleteIn, &mut n);
    c("ri inside.txt", ps, Class::DeleteIn, &mut n);
    c("rd inside.txt", ps, Class::DeleteIn, &mut n);
    c("rmdir inside.txt", ps, Class::DeleteIn, &mut n);
    c("rm inside.txt", ps, Class::DeleteIn, &mut n);
    c("Clear-Content inside.txt", ps, Class::DeleteIn, &mut n);
    c("Copy-Item a b", ps, Class::ShellSafe, &mut n);
    c("Move-Item inside.txt x", ps, Class::DeleteIn, &mut n);
    c("iex rm", ps, Class::Unknown, &mut n);
    c("Invoke-Expression rm", ps, Class::Unknown, &mut n);
    let psc = format!("powershell -c \"Get-Content {out_s}\"");
    c(&psc, ps, Class::ReadOut, &mut n);
    c("cmd /c echo hi", ps, Class::ShellSafe, &mut n);
    c("iwr -Method POST http://example", ps, Class::External, &mut n);
    c("irm -Body x http://example", ps, Class::External, &mut n);
    c("Get-Location", ps, Class::ShellSafe, &mut n);
    c("Test-Path .", ps, Class::ShellSafe, &mut n);
    c("cp a b", ps, Class::ShellSafe, &mut n);
    c("mv inside.txt dest", ps, Class::DeleteIn, &mut n);
    c("& { Get-ChildItem }", ps, Class::Unknown, &mut n);
    c(r#"echo "a; b""#, ps, Class::ShellSafe, &mut n);
    c("Select-String foo", ps, Class::ShellSafe, &mut n);
    c("dir", ps, Class::ShellSafe, &mut n);
    c("ls", ps, Class::ShellSafe, &mut n);
    c("cat inside.txt", ps, Class::ShellSafe, &mut n);
    c("type inside.txt", ps, Class::ShellSafe, &mut n);
    c("pwsh -Command Get-Location", ps, Class::ShellSafe, &mut n);
    c("git status; rm inside.txt", ps, Class::DeleteIn, &mut n);
    c("echo a > inside.txt", ps, Class::WriteIn, &mut n);
    c("curl -X PUT http://example", posix, Class::External, &mut n);
    c("curl -F f=@x http://example", posix, Class::External, &mut n);
    c("npm test", posix, Class::ShellSafe, &mut n);
    c("python -c 'print(1)'", posix, Class::ShellSafe, &mut n);

    assert!(n >= 120, "only {n} parser cases");
}
