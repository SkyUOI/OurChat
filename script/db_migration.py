#!/usr/bin/env python3

"""Run the server's SeaORM migrations."""

import os
import subprocess
import sys
from pathlib import Path


def main() -> int:
    server_dir = Path(__file__).resolve().parents[1] / "server"
    env = os.environ.copy()
    env.setdefault("DATABASE_URL", "postgres://postgres:123456@localhost:5432/OurChat")

    try:
        return subprocess.run(
            ["sea", "migrate", *sys.argv[1:]],
            cwd=server_dir,
            env=env,
            check=False,
        ).returncode
    except FileNotFoundError:
        print("SeaORM CLI (sea) was not found on PATH.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
