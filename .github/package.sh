#!/usr/bin/env bash
# Puts the program that was just built in a package of a release, and tries that:  package.sh <version> <system>
# The names are those that editor/src/update.rs looks for.
set -euo pipefail

version=$1 system=$2
here=$PWD
program=$here/target/release/groningen-map-editor
package=$here/packages/groningen-map-editor-$version-$system.zip
mkdir -p packages
# On a runner this goes away with it.
try=$(mktemp -d)
mkdir "$try/home" "$try/package"

case $system in
macos-*)
    # The program makes its own bundle.
    HOME=$try/home "$program" --install
    app="$try/home/Applications/Groningen Map Editor.app"
    # By nobody that Apple knows, but whole: a downloaded app without any signature is called damaged.
    codesign --force --deep --sign - "$app"
    ditto -c -k --keepParent "$app" "$package"
    rm -r "$app"
    ditto -x -k "$package" "$try/package"
    codesign --verify --deep --strict "$try/package/Groningen Map Editor.app"
    unpacked="$try/package/Groningen Map Editor.app/Contents/MacOS/groningen-map-editor"
    installed="$app/Contents/MacOS/groningen-map-editor"
    ;;
windows-*)
    (cd target/release && 7z a -bd -mx=9 "$(cygpath -w "$package")" groningen-map-editor.exe)
    7z x -bd "-o$(cygpath -w "$try/package")" "$(cygpath -w "$package")"
    LOCALAPPDATA=$(cygpath -w "$try/home") APPDATA=$(cygpath -w "$try/home")
    export LOCALAPPDATA APPDATA
    mkdir -p "$try/home/Microsoft/Windows/Start Menu/Programs"
    unpacked=$try/package/groningen-map-editor.exe
    installed="$try/home/Programs/Groningen Map Editor/groningen-map-editor.exe"
    ;;
linux-*)
    strip "$program"
    (cd target/release && zip -9 -q "$package" groningen-map-editor)
    unzip -q "$package" -d "$try/package"
    unpacked=$try/package/groningen-map-editor
    installed=$try/home/.local/bin/groningen-map-editor
    ;;
*)
    echo "there is no package for $system" >&2
    exit 1
    ;;
esac

HOME=$try/home "$unpacked" --install
if [[ $system = windows-* ]]; then
    [ -f "$try/home/Microsoft/Windows/Start Menu/Programs/Groningen Map Editor.lnk" ]
fi
says=$("$installed" --version)
echo "the installed program says: $says"
[ "${says%$'\r'}" = "$version" ]
ls -l "$package"
