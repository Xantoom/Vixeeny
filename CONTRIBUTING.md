# Contributing

Thanks for helping. The short version: open an issue first for anything big, keep changes small,
and make sure the checks below pass.

## Build and check

On Windows, with the MSVC toolchain:

```
cargo xtask build-native ffmpeg
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Every build links FFmpeg. Put its zip at `native\build\work\ffmpeg.zip`: build it with
`packaging/ffmpeg/build.sh` (Docker), or take the one of a CI run (`gh run download -n ffmpeg -D
native/build/work`). `cargo xtask build-native ffmpeg` unpacks it. Set
`FFMPEG_DIR=native\build\work\ffmpeg-prebuilt` and put its `bin` folder in `PATH` so the tests
find the DLLs.

Clippy runs with warnings as errors (the lints are in the workspace `Cargo.toml`). Vixeeny is a
Windows program; from Linux or WSL the workspace can be checked and its tests run with
[`cargo-xwin`](https://github.com/rust-cross/cargo-xwin) (`cargo xwin clippy --target
x86_64-pc-windows-msvc …`).

Release builds also need the image libraries: `cargo xtask build-native` from a Visual Studio
developer prompt with NASM on the `PATH` (it builds libjxl, jpegli, libjpeg-turbo and
libultrahdr; see `native/versions.toml`),
then set `PKG_CONFIG_PATH=native\build\work\prefix\lib\pkgconfig` and build `vixeeny-app`
with `--features native-codecs`. `cargo xtask dist` gathers the release files.

CI runs clippy and the tests with those libraries
(`cargo clippy --workspace --lib --bins --tests --examples --features vixeeny-app/native-codecs -- -D warnings`,
`cargo test --workspace --tests --features vixeeny-app/native-codecs`): without the feature, the native image codecs
and their generated bindings are not built, so a change can pass the commands above and fail in CI.

To try a change in the real app, `cargo build --profile quick` builds it optimized like a
release but without link-time optimization: a rebuild takes seconds instead of half a minute.
The programs land in `target\quick`, and they need the FFmpeg DLLs beside them.

The UI tests render every window without a display; set `VIXEENY_SCREENSHOTS=<folder>` to keep
the images (`cargo test -p vixeeny-overlay`).

## Rules the project holds to

- **Logic that can be pure is pure** and has tests: put it in a crate without OS code. A bug fix
  comes with a test that fails without it.
- **No console window, ever**: both programs use the Windows subsystem, and anything they start
  is a windowed program or runs with `CREATE_NO_WINDOW`.
- **No unsafe without a `// SAFETY:` comment**, no `unwrap` in non-test code (clippy enforces it).
- **Licences**: GPL-3.0-or-later project; a new dependency must pass `cargo deny check`
  (`deny.toml` lists the allowed licences). Record native libraries in `native/versions.toml`.
- **Text for users** lives in `crates/vixeeny-common/src/i18n.rs` (English and French);
  see [docs/TRANSLATING.md](docs/TRANSLATING.md). A new codec is data: see
  [docs/ADDING_A_CODEC.md](docs/ADDING_A_CODEC.md).
- Commits: a short imperative subject (`feat(editor): …`, `fix: …`, `docs: …`).

## Reporting a bug

Use **Settings → About → Report a problem**: it sends a report (system info, settings, logs of the
last days) without an account, and its **View the report** button opens the same text. After a crash
the same window offers to send one, with the minidump. Without the app: `vixeeny-app --system-info`.

A crash is written as addresses (`vixeeny-app.exe+0x1a2b3c`): the programs carry no debug
information. Each release workflow run keeps a `Vixeeny-<version>-symbols.zip` artifact, and
`cargo xtask symbolize <that archive> <report or crash note>` prints the text with the function
at each address. Use the archive of the version that crashed.
