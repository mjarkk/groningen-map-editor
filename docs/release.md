# Making a release

Releases are made by hand, on a Mac with Apple silicon, with Claude. There is no pipeline: one with GitHub Actions existed for a day in December 2026 and was removed.

People's editors look at the [releases](https://github.com/mjarkk/groningen-map-editor/releases) of this repository and install a newer one by themselves
(`editor/src/update.rs`). So a release goes to everybody within hours, and people on a system that has no package in it get
an error on their Config page instead.

## Steps

1. Take a clean checkout of `main`. The version is higher than that of every release, as `0.2.0`.
2. Build the three programs, each with `GME_VERSION=<version>` in the environment. A builder that passes no environment takes the version from
   `.cargo/config.toml`: change it there first. `package.sh` refuses a program with another version. Use `--locked`.
3. Run `cargo test --workspace --locked` on the Mac.
4. Pack each of them:

   ```sh
   release/package.sh 0.2.0 macos-aarch64 target/release/groningen-map-editor
   release/package.sh 0.2.0 linux-x86_64 <path of the program for Linux>
   release/package.sh 0.2.0 windows-x86_64 <path of the program for Windows>.exe
   ```

   It installs and runs only the one for the system that it is on, and says so for the others. Start those once on a real computer before they go out.
5. All three belong in one release, with their checksums:

   ```sh
   cd packages
   ls groningen-map-editor-0.2.0-{linux-x86_64,windows-x86_64,macos-aarch64}.zip
   shasum -a 256 groningen-map-editor-0.2.0-*.zip > SHA256SUMS
   gh release create v0.2.0 --draft --target "$(git rev-parse HEAD)" --title 0.2.0 --generate-notes groningen-map-editor-0.2.0-*.zip SHA256SUMS
   ```

6. A draft is seen by nobody else, and has no tag yet. Publish it only when the user says so: `gh release edit v0.2.0 --draft=false`.

Never replace a package of a published release: make a new version.

## macOS

`MACOSX_DEPLOYMENT_TARGET=11.0 GME_VERSION=0.2.0 cargo build --release --locked -p editor`

- Without `MACOSX_DEPLOYMENT_TARGET` the program may ask for the macOS that it was built on.
- Xcode's Metal Toolchain is not needed: `editor/Cargo.toml` has `runtime_shaders`.
- `package.sh` signs the app without a name (`codesign --sign -`). A downloaded app without any signature is called damaged; with this one people can choose *Open Anyway*.
  To be rid of that message it takes a membership of the Apple Developer Program, a Developer ID certificate and notarization.

Built, tested and packed on macOS 26 with Apple silicon on 30 December 2026.

## Linux

The program asks for the C library of the system that it was built on, or newer. So build it in Ubuntu 22.04 (glibc 2.35), not on something newer. In a fresh
`ubuntu:22.04` this is all that it takes, besides [rustup](https://rustup.rs):

```sh
apt-get update && apt-get install -y --no-install-recommends build-essential clang cmake curl ca-certificates git pkg-config \
    libfontconfig-dev libfreetype-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libvulkan1 mesa-vulkan-drivers   # these two only for the tests, which draw on the processor
GME_VERSION=0.2.0 cargo build --release --locked -p editor
objdump -T target/release/groningen-map-editor | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1   # GLIBC_2.35
```

Done like this on computers with x86_64 on 30 December 2026, tests included.

**Not tried: on the Mac.** There it takes a container for the other processor, `docker run --platform linux/amd64 ubuntu:22.04`, which is emulated and so slow; Docker Desktop has the
setting "Use Rosetta for x86_64/amd64 emulation". Give it its own `CARGO_TARGET_DIR` that stays, or everything is compiled again each time. Tests that measure time or limit memory may
fail only because of the emulation.

## Windows

On Windows itself it is `cargo build --release --locked -p editor`, with the Visual Studio Build Tools. Built like this, with all tests passing (also a whole update, with
the shortcut in the start menu), on Windows Server 2025 on 30 December 2026. **Nobody has opened its window on Windows yet.**

**Not tried: on the Mac.** [cargo-xwin](https://github.com/rust-cross/cargo-xwin) builds for `x86_64-pc-windows-msvc` elsewhere. By what the sources say, this is needed:

- **Shaders.** `gpui_renderer_d3d11` 0.3.0 compiles them during the build with Microsoft's `fxc.exe`. On another system a release build stops with a panic, unless `GPUI_SHADERS_DIR` names a
  folder with the 16 `.cso` files of a build on Windows with the same version of gpui. A debug build goes on without them, and gives a program that cannot draw: never release that.
  They come from one build on any Windows computer (`target/release/build/`, in the `out` of `gpui_renderer_d3d11`), or from `fxc.exe` of the Windows SDK run under Wine on
  `src/shaders.hlsl` of that crate; its `build.rs` has the arguments. They only change with gpui, so they can be kept in this repository.
- **C and C++** (`aws-lc-sys`, `lua-src`, `zstd-sys`, `meshopt`): a full LLVM for `clang-cl` (`brew install llvm`), and `ninja` for what uses CMake. NASM is not needed: `aws-lc-sys` has its
  objects with it.
- **The manifest** of `gpui` goes through `embed-resource`, which looks for `llvm-rc` in `PATH`. Homebrew does not put its LLVM there by itself.
- cargo-xwin downloads Microsoft's C runtime and Windows SDK. Using it means accepting their license.

The faults that only Windows showed, for whoever changes this code: names of files in the map have `/` in them, so make them with `level::relative` and never from the text of a path; and a
program with a window has no output by itself, so `system::look_for_terminal` takes the terminal only when nobody else reads what it prints.

Without a signature Windows warns people about every new version. A certificate costs about 150 to 300 dollars a year; Microsoft's cheaper Artifact Signing takes companies in
the EU, but no private persons there.
