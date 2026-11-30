"""Compile the debug and release SQLite workers for Flutter Web."""

import shutil
import subprocess
import tempfile
from pathlib import Path

CLIENT = Path(__file__).resolve().parents[1] / "client"


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="ourchat-drift-worker-") as directory:
        builds = (("drift_worker.js", "-O1"), ("drift_worker.min.js", "-O4"))
        for output, optimization in builds:
            subprocess.run(
                [
                    "dart",
                    "compile",
                    "js",
                    optimization,
                    "--no-source-maps",
                    "web/drift_worker.dart",
                    "-o",
                    str(Path(directory) / output),
                ],
                cwd=CLIENT,
                check=True,
            )

        for output, _ in builds:
            shutil.copyfile(Path(directory) / output, CLIENT / "web" / output)


if __name__ == "__main__":
    main()
