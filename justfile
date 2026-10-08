# Prefer rustup's shims over distro cargo, so the toolchain pinned in
# rust-toolchain.toml (nightly) is actually used
export PATH := env_var_or_default("HOME", "/") / ".cargo/bin" + ":" + env_var("PATH")

count:
    tokei . --exclude client/web/drift_worker.js --exclude client/web/drift_worker.min.js

merge_and_push:
    git checkout main
    git merge dev
    git push
    git checkout dev

# ---------------- formatting (write mode, run manually) ----------------

# Format all code
fmt: rsfmt buffmt pyfmt dartfmt webfmt

# Format Rust code
rsfmt:
    @cargo fmt || echo "rust is not installed. Ignored"

# Format protobuf files
buffmt:
    @buf format --write --path service || echo "buf is not installed. Ignored"

# Format Python scripts
pyfmt:
    @ruff format || echo "ruff is not installed. Ignored"

# Format Dart code
dartfmt:
    @cd client && dart format ./ || echo "dart is not installed. Ignored"

# Format web-panel (TypeScript/JavaScript)
webfmt:
    @cd server/web-panel && pnpm run format || echo "pnpm is not installed. Ignored"

# ---------------- mandatory checks (pre-commit hook) ----------------

# Enable the pre-commit hook for this clone (run once after cloning)
install-hooks:
    git config core.hooksPath .githooks
    @echo "pre-commit hook enabled ('git commit --no-verify' bypasses it)"

# Run every mandatory check, fastest first; the pre-commit hook runs this.
# Tools that are not installed are skipped with a warning, but any check that
# actually runs and fails aborts the commit.
check: check-typos check-rsfmt check-buffmt check-pyfmt check-dartfmt check-webfmt check-clippy
    @echo "all checks passed"

check-typos:
    #!/usr/bin/env sh
    if command -v typos >/dev/null 2>&1; then
        typos || { echo "FAIL: typos found (same check as CI); fix them and re-commit"; exit 1; }
    else
        echo "warn: typos is not installed, skipping typo check"
    fi

check-rsfmt:
    #!/usr/bin/env sh
    if command -v cargo >/dev/null 2>&1; then
        cargo fmt --check || { echo "FAIL: cargo fmt --check (same as CI); run 'just fmt', re-stage and re-commit"; exit 1; }
    else
        echo "warn: cargo is not installed, skipping Rust format check"
    fi

check-buffmt:
    #!/usr/bin/env sh
    if command -v buf >/dev/null 2>&1; then
        buf format --exit-code --diff --path service && buf lint --path service || { echo "FAIL: buf format/lint; run 'just buffmt' to fix formatting"; exit 1; }
    else
        echo "warn: buf is not installed, skipping protobuf checks"
    fi

check-pyfmt:
    #!/usr/bin/env sh
    if command -v ruff >/dev/null 2>&1; then
        ruff format --check || { echo "FAIL: ruff format --check; run 'just pyfmt' to fix"; exit 1; }
    else
        echo "warn: ruff is not installed, skipping Python format check"
    fi

check-dartfmt:
    #!/usr/bin/env sh
    if command -v dart >/dev/null 2>&1; then
        cd client || exit 1
        # generated file: CI formats it before the global check, mirror that
        dart format lib/l10n/app_localizations.dart >/dev/null || exit 1
        dart format ./ --set-exit-if-changed || { echo "FAIL: dart format (same as CI); run 'just dartfmt', re-stage and re-commit"; exit 1; }
    else
        echo "warn: dart is not installed, skipping Dart format check"
    fi

check-webfmt:
    #!/usr/bin/env sh
    if [ ! -x server/web-panel/node_modules/.bin/prettier ]; then
        echo "warn: prettier is not installed (run 'pnpm install' in server/web-panel), skipping web-panel format check"
    else
        cd server/web-panel || exit 1
        pnpm run format:check || { echo "FAIL: prettier check; run 'just webfmt' to fix"; exit 1; }
    fi

check-clippy:
    #!/usr/bin/env sh
    if command -v cargo >/dev/null 2>&1; then
        cargo clippy --all-targets --all-features -- -D warnings || { echo "FAIL: clippy (same command as CI); fix the warnings above"; exit 1; }
    else
        echo "warn: cargo is not installed, skipping clippy"
    fi
