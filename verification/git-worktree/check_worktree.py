"""Observe Git worktree identity and patch portability in a disposable repository."""
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]


def git(workdir, *args, input_data=None):
    result = subprocess.run(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "core.autocrlf=false", *args],
        cwd=workdir,
        input=input_data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=20,
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(f"Git {args[0]} failed with exit {result.returncode}")
    return result.stdout


def canonical_git_path(workdir, option):
    return Path(git(workdir, "rev-parse", "--path-format=absolute", option).decode("utf-8").strip()).resolve()


def main():
    state_dir = (ROOT / ".ai").resolve()
    if not state_dir.is_relative_to(ROOT):
        raise RuntimeError("The verification directory must remain in the checkout")
    state_dir.mkdir(exist_ok=True)
    with TemporaryDirectory(prefix="worktree-poc-", dir=state_dir) as temp_dir:
        area = Path(temp_dir).resolve()
        if not area.is_relative_to(state_dir):
            raise RuntimeError("Unexpected disposable directory")
        first, linked, clone = (area / name for name in ("main", "linked", "clone"))
        first.mkdir()
        git(first, "init", "--initial-branch=main")
        sample = "specimen.txt"
        before = b"fixture before\n"
        after = b"fixture after\n"
        (first / sample).write_bytes(before)
        git(first, "add", "--", sample)
        git(first, "-c", "commit.gpgsign=false", "-c", "user.name=Stage 0 Fixture", "-c", "user.email=fixture@example.invalid",
            "commit", "-m", "test: add synthetic fixture")
        git(first, "worktree", "add", "-b", "fixture-linked", str(linked))
        git(area, "clone", "--no-hardlinks", "--", str(first), str(clone))

        if git(first, "symbolic-ref", "HEAD") != git(clone, "symbolic-ref", "HEAD"):
            raise AssertionError("The independent clone did not preserve the source branch")
        if git(first, "rev-parse", "HEAD") != git(clone, "rev-parse", "HEAD"):
            raise AssertionError("The independent clone did not preserve the starting revision")
        if canonical_git_path(first, "--git-common-dir") != canonical_git_path(linked, "--git-common-dir"):
            raise AssertionError("Linked worktree did not share common repository metadata")
        exact_paths = {canonical_git_path(tree, "--git-dir") for tree in (first, linked, clone)}
        if len(exact_paths) != 3:
            raise AssertionError("Git returned indistinguishable exact worktree metadata locations")

        (first / sample).write_bytes(after)
        if (linked / sample).read_bytes() != before or (clone / sample).read_bytes() != before:
            raise AssertionError("Synthetic working-tree mutation leaked into another checkout")
        patch = git(first, "diff", "--binary", "HEAD", "--", sample)
        if not patch:
            raise AssertionError("Git emitted no recovery patch")
        git(clone, "apply", "--check", "--index", "-", input_data=patch)
        git(clone, "apply", "--index", "-", input_data=patch)
        if (clone / sample).read_bytes() != after or (linked / sample).read_bytes() != before:
            raise AssertionError("The recovery patch did not apply in exactly the intended checkout")
    print("Git worktree identity, independent same-branch checkout and recovery patch verified")


if __name__ == "__main__":
    main()
