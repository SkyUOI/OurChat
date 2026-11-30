import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main() -> None:
    sources = sorted(
        path.relative_to(ROOT) for path in (ROOT / "service").rglob("*.proto")
    )
    subprocess.run(
        ["protoc", "--dart_out=grpc:client/lib", *sources],
        cwd=ROOT,
        check=True,
    )
    subprocess.run(["dart", "format", "client/lib/service"], cwd=ROOT, check=True)


if __name__ == "__main__":
    main()
