# plant guard


`plant guard` checks that no fork pull request can reach a self-hosted
runner: every `runs-on` must be a hosted image or the fail-closed same-repo
form, every self-hosted label must be one the repository declares, and no
self-hosted job may run under a trigger a fork can cause. It is the shared
checker for pulseengine repositories, ported from relay's
`check-selfhosted-fork-guard.rs`.

```toml
# plant-guard.toml
fallback = "ubuntu-24.04"                            # default
labels = ["self-hosted", "linux", "x64", "light"]

[[exempt]]                     # holds only for push/schedule/workflow_dispatch/release
workflow = "nightly.yml"
reason = "schedule only"
```

```sh
plant guard            # exit 0 ok, 1 violation or nothing compared, 2 could not read
plant docs guard       # the full rules
```

`plant guard` also builds as a WASI (p2) component, work in progress. The
component build leaves out the controls runner, which starts a shell and git.
CI job `guard (wasi)` runs it under wasmtime 50.0.2 and requires the native
guard's stdout and exit code on plant's own workflows and
`tests/fixtures/guard-wasi`. Two planted controls in `ci-controls.wasi.toml`
show the job can fail: an unguarded workflow, and a build whose exit codes
collapse to 0/1. The advisory CI job `guard (kiln)` runs the same 7 cases under
kiln v0.9.1 on the meld-fused component (`meld fuse --reproducible`), with one
planted control in `ci-controls.kiln.toml`; kiln 0.9.0 hung on x86_64 Linux
(kiln#748). Build it with Rust 1.100 or later: with 1.99.1, exit 2 reaches
the host as 1.

```sh
cargo build --locked --target wasm32-wasip2 --release
wasmtime run -S cli-exit-with-code=y --dir .::. \
  target/wasm32-wasip2/release/plant.wasm guard .
```


From the first release built with this workflow, the component ships as
`plant-X.Y.Z-wasm32-wasip2.wasm`, listed in the cosign-signed
`SHA256SUMS.txt` (signer `release.yml@refs/tags/vX.Y.Z`) and covered by the
build provenance. The release job ships it only after the same 7 cases agree
with the native build under wasmtime. A browser can run it through jco: one
`instantiate()` per run, since an instance runs once (seam plant#60).
