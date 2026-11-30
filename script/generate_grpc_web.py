import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def main() -> None:
    panel = ROOT / "server" / "web-panel"
    plugin = panel / "node_modules" / ".bin" / "protoc-gen-ts"
    if not plugin.is_file():
        sys.exit(
            "Install the web panel dependencies before generating its gRPC client."
        )

    output = panel / "src" / "api"
    output.mkdir(parents=True, exist_ok=True)
    sources = sorted(
        path.relative_to(ROOT) for path in (ROOT / "service").rglob("*.proto")
    )
    subprocess.run(
        [
            "protoc",
            f"--plugin=protoc-gen-ts={plugin}",
            f"--ts_out={output}",
            "--ts_opt=eslint_disable",
            *sources,
        ],
        cwd=ROOT,
        check=True,
    )


if __name__ == "__main__":
    main()
