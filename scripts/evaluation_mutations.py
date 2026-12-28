"""Exercise the independent endpoint tests against a pinned local release, offline."""

from pathlib import Path
import shutil
import subprocess
import tempfile

from history_eval import RELEASE, export

ROOT = Path(__file__).resolve().parents[1]
FAULTS = {
    "preserves_endpoint_semantics": ("port: Some(socket.port()),", "port: None,"),
    "debug_hides_even_unparseable_endpoints": (
        "self.user_isp_ip.as_ref().map(|_| REDACTED)", "self.user_isp_ip"),
}


def check(folder, failure=None):
    result = subprocess.run(
        ["cargo", "test", "--locked", "--offline", "--all-features", "--test", "endpoint_behavior"],
        cwd=folder, capture_output=True, text=True, timeout=900)
    lines = result.stdout.splitlines()
    if result.returncode != (101 if failure else 0) or not all(
        f"test {name} ... {'FAILED' if name == failure else 'ok'}" in lines for name in FAULTS
    ):
        raise RuntimeError(result.stderr + result.stdout)
    print("Detected " + failure if failure else "Baseline passed", flush=True)


def main():
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT)

    with tempfile.TemporaryDirectory() as temp:
        folder = Path(temp) / "release"
        export(git, RELEASE, folder)
        for name in ["tests/endpoint_behavior.rs", "tests/fixtures/endpoint-v5.txt"]:
            shutil.copyfile(ROOT / name, folder / name)
        source = folder / "src/api/agent_connection_info.rs"
        original = source.read_text(encoding="utf-8")
        check(folder)
        for name, (old, new) in FAULTS.items():
            if original.count(old) != 1:
                raise ValueError("Mutation target changed")
            source.write_text(original.replace(old, new), encoding="utf-8")
            check(folder, name)


if __name__ == "__main__":
    main()
