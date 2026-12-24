# Working on Potato

Use Rust 1.90 or newer. Windows builds need the MSVC build tools. Linux integration tests need [cgroup v2 delegation](docs/integrations.md#linux), `taskset`, `cmp` and a POSIX shell. Run `cargo test --release --locked --bin potato` for the unit tests alone.

```powershell
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --release --locked -- --test-threads=1
```

Run the integration tests one at a time so file events and temporary windows don’t interfere with other tests. To test an extracted release, set `POTATO_TEST_BIN` to the absolute path of its executable. Use disposable fixtures for anything that writes files.

For a bug report, include `potato --version`, your OS, a small command that reproduces the issue and the result you expected. Check reports and filenames for private information before sharing.

For changes to the runner, include a failing case. For example, an exporter that exits successfully after skipping a write should fail the same check that a working exporter passes.

## Build the Windows ZIP

Run `.\scripts\package.ps1` for the host architecture. To test and package the 32-bit executable on x64 Windows, install the MSVC x86 build tools and run the following commands.

```powershell
rustup target add i686-pc-windows-msvc
cargo test --release --locked --target i686-pc-windows-msvc -- --test-threads=1
.\scripts\package.ps1 -Target i686-pc-windows-msvc
```

Extract the ZIP from `target` into an empty directory and run `.\bin\potato.exe demo`. Open `.potato/demo/report.html` and check that the streaming implementation produces the same CSV. Both implementations live in [demo.rs](src/demo.rs).

[CI](.github/workflows/ci.yml) builds Windows and Linux artifacts. The [composite action](action.yml) compares two builds in the same job.

## Licensing

Potato uses the [MIT License with the Commons Clause](LICENSE). Reports embed the Latin variable font [Geist](https://fontsource.org/fonts/geist) from `@fontsource-variable/geist` 5.3.1 under the [SIL Open Font License](assets/OFL.txt).
