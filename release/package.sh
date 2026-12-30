#!/usr/bin/env bash
# Puts a program that was built in a package for a release:  release/package.sh <version> <system> <program>
# <system> is linux-x86_64, windows-x86_64 or macos-aarch64. The names, outside and inside, are those that editor/src/update.rs looks for.
# How a release is made: docs/release.md
set -euo pipefail

if [ $# != 3 ]; then
    sed -n '2,4s/^# //p' "$0" >&2
    exit 1
fi
version=$1 system=$2 program=$3
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-z0-9.]+)?$ ]]; then
    echo "a version looks like 0.2.0, not like $version" >&2
    exit 1
fi
[ -f "$program" ] || { echo "$program is not there" >&2; exit 1; }
program=$(cd "$(dirname "$program")" && pwd)/$(basename "$program")

case $(uname -s)-$(uname -m) in
Darwin-arm64) here=macos-aarch64 ;;
Linux-x86_64) here=linux-x86_64 ;;
*) here=other ;;
esac
case $system in
linux-x86_64) name=groningen-map-editor kind='ELF 64-bit.*x86-64' ;;
windows-x86_64) name=groningen-map-editor.exe kind='PE32\+.*x86-64' ;;
macos-aarch64) name="Groningen Map Editor.app" kind='Mach-O 64-bit.*arm64' ;;
*)
    echo "there is no package for $system" >&2
    exit 1
    ;;
esac
if ! file -b "$program" | grep -qE "$kind"; then
    echo "$program is not for $system: $(file -b "$program")" >&2
    exit 1
fi
# An editor that does not know its version never updates itself. This finds that mistake also for a system that cannot be tried here.
if ! LC_ALL=C grep -aqF -- "GME_VERSION=$version;" "$program"; then
    echo "$program was not built with GME_VERSION=$version" >&2
    exit 1
fi

to=$PWD/packages/groningen-map-editor-$version-$system.zip
rm -f "$to"
try=$(mktemp -d)
package=$try/package.zip
trap 'rm -rf "$try"' EXIT
mkdir "$try/home" "$try/in" "$try/out"

if [ $system = macos-aarch64 ]; then
    if [ $here != $system ]; then
        echo "the package for macOS is made on a Mac with Apple silicon: the program makes its own bundle there" >&2
        exit 1
    fi
    HOME=$try/home "$program" --install
    app="$try/home/Applications/$name"
    # By nobody that Apple knows, but whole: a downloaded app without any signature is called damaged.
    codesign --force --deep --sign - "$app"
    ditto -c -k --keepParent "$app" "$package"
    rm -r "$app"
    ditto -x -k "$package" "$try/out"
    codesign --verify --deep --strict "$try/out/$name"
    unpacked="$try/out/$name/Contents/MacOS/groningen-map-editor"
    installed="$app/Contents/MacOS/groningen-map-editor"
else
    cp "$program" "$try/in/$name"
    chmod +x "$try/in/$name"
    (cd "$try/in" && zip -9 -q "$package" "$name")
    unzip -q "$package" -d "$try/out"
    cmp "$program" "$try/out/$name"
    unpacked=$try/out/$name
    installed=$try/home/.local/bin/groningen-map-editor
fi

if [ $here = $system ]; then
    env -u XDG_DATA_HOME HOME="$try/home" "$unpacked" --install
    says=$("$installed" --version)
    [ "$says" = "$version" ] || { echo "the installed program says $says, not $version" >&2; exit 1; }
    echo "tried: it installs itself and says that it is $says"
else
    echo "NOT TRIED: a program for $system does not run here. Its package was only made and unpacked again"
fi
mkdir -p packages
mv "$package" "$to"
ls -l "$to"
