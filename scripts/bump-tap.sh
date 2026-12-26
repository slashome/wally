#!/bin/sh
set -eu

usage() {
    echo "usage: $(basename "$0") <tap-dir> <tag> <cli-tarball> <app-zip>" >&2
    exit 64
}

[ "$#" -eq 4 ] || usage
tap=$1
TAG=$2
FORMULA_SHA=$(shasum -a 256 "$3" | cut -d' ' -f1)
CASK_SHA=$(shasum -a 256 "$4" | cut -d' ' -f1)
VERSION=${TAG#v}
export TAG FORMULA_SHA CASK_SHA VERSION

perl -0pi -e '
    s{(releases/download/)v[^/]+/wally-v[^/"]+(-universal-apple-darwin\.tar\.gz"\s*\n\s*sha256 ")[0-9a-f]+"}{$1$ENV{TAG}/wally-$ENV{TAG}$2$ENV{FORMULA_SHA}"}
        or die "no url and sha256 to update in the formula\n";
' "$tap/Formula/wally.rb"

perl -0pi -e '
    s{^(  version ")[^"]+("\s*\n  sha256 ")[0-9a-f]+"}{$1$ENV{VERSION}$2$ENV{CASK_SHA}"}m
        or die "no version and sha256 to update in the cask\n";
' "$tap/Casks/wally-app.rb"
