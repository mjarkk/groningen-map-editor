# Making a release

Releases are made by hand, on a Mac with Apple silicon, with Claude. There is no pipeline: one with GitHub Actions existed for a day in December 2026 and was removed.

People's editors look at the [releases](https://github.com/mjarkk/groningen-map-editor/releases) of this repository and install a newer one by themselves
(`editor/src/update.rs`). So a release goes to everybody within hours, and people on a system that has no package in it get
an error on their Config page instead.

## Steps

1. Take a clean checkout of `main`. The version is higher than that of every release, as `0.2.0`. Put it in `.cargo/config.toml` and in `Cargo.toml`, and run
   `cargo update --workspace` for `Cargo.lock`. Commit the three together and push: every build of that commit has it.
2. Run `cargo test --workspace --locked` on the Mac.
3. Build all three from that same commit:
   - macOS on the Mac itself: `MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --locked -p editor`
   - Linux and Windows by the builder on komputer. It builds what is on GitHub, both in about half a minute, or some minutes when dependencies
     changed. `curl http://komputer:4780/` gives its instructions.

     ```sh
     curl -N http://komputer:4780/build -d ref=<commit>     # must end with DONE
     curl -fO http://komputer:4780/packages/groningen-map-editor-<first 10 of the commit>-linux-x86_64.zip
     curl -fO http://komputer:4780/packages/groningen-map-editor-<first 10 of the commit>-windows-x86_64.zip
     ```

4. Unpack those two, each in a folder of its own, and pack all three under the names of a release:

   ```sh
   release/package.sh 0.2.0 macos-aarch64 target/release/groningen-map-editor
   release/package.sh 0.2.0 linux-x86_64 linux/groningen-map-editor
   release/package.sh 0.2.0 windows-x86_64 windows/groningen-map-editor.exe
   ```

   It refuses a program with another version. It installs and runs only the one for the system that it is on, and says so for the others. Start those once on a real computer before they go out.
5. All three belong in one release, with their checksums:

   ```sh
   cd packages
   ls groningen-map-editor-0.2.0-{linux-x86_64,windows-x86_64,macos-aarch64}.zip
   shasum -a 256 groningen-map-editor-0.2.0-*.zip > SHA256SUMS
   gh release create v0.2.0 --target <commit> --title 0.2.0 --generate-notes groningen-map-editor-0.2.0-*.zip SHA256SUMS
   ```

   This publishes it at once. Nobody sees it before all files are there: `gh` makes a draft first, by itself.

Never replace a package of a published release: make a new version.

## macOS

- Without `MACOSX_DEPLOYMENT_TARGET` the program may ask for the macOS that it was built on.
- Xcode's Metal Toolchain is not needed: `editor/Cargo.toml` has `runtime_shaders`.
- `package.sh` signs the app without a name (`codesign --sign -`). A downloaded app without any signature is called damaged; with this one people can choose *Open Anyway*.
  To be rid of that message it takes a membership of the Apple Developer Program, a Developer ID certificate and notarization.

Built, tested and packed on macOS 26 with Apple silicon on 30 December 2026.

## Linux

The program asks for the C library of the system that it was built on, or newer. So the builder uses Ubuntu 22.04 (glibc 2.35). It does not run the tests: that is done on the computer
where somebody works on the code.

## Windows

The builder compiles it on Linux with [cargo-xwin](https://github.com/rust-cross/cargo-xwin), and GPUI's shaders with Microsoft's `fxc.exe` under Wine. When GPUI is updated and the build stops
at its shaders, look there first: without them a program cannot draw. The program is never started by the builder.

On Windows itself it is `cargo build --release --locked -p editor`, with the Visual Studio Build Tools. All tests passed like that on Windows Server 2025 on 30 December 2026, with a whole
update and the shortcut in the start menu. **Nobody has opened its window on Windows yet**, nor started a program of the builder there.

The faults that only Windows showed, for whoever changes this code: names of files in the map have `/` in them, so make them with `files::relative` and never from the text of a path; and a
program with a window has no output by itself, so `system::look_for_terminal` takes the terminal only when nobody else reads what it prints.

Without a signature Windows warns people about every new version. A certificate costs about 150 to 300 dollars a year; Microsoft's cheaper Artifact Signing takes companies in
the EU, but no private persons there.
