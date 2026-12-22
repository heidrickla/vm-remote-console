#!/usr/bin/env bash
# licenses.sh <target>...: write this project's license and those of the crates it links to
# target/licenses.txt, which every package carries.
set -euo pipefail
cd "$(dirname "$0")/.."
filters=(); for t in "$@"; do filters+=(--filter-platform "$t"); done
mkdir -p target
{
    cat LICENSE
    printf '\nThis program contains the following third-party crates.\n'
    # cargo tree lists what is linked; cargo metadata says where each crate's files are.
    cargo tree --locked -e normal --prefix none -f '{p}' -p vm-remote-console -p native-device \
        "${filters[@]/--filter-platform/--target}" | awk '{sub(/^v/, "", $2); print $1, $2}' | sort -u > target/linked.txt
    cargo metadata --locked --format-version 1 "${filters[@]}" |
        jq -r '.packages[] | [.name, .version, (.license // "see its files"), (.repository // ""), .manifest_path] | @tsv' |
        sort -u |
        while IFS=$'\t' read -r name version license repository manifest; do
            grep -qxF "$name $version" target/linked.txt || continue
            case "$name" in vm-remote-console|native-device|mks|vcenter) continue ;; esac
            printf '\n==== %s %s (%s) %s\n' "$name" "$version" "$license" "$repository"
            find "$(dirname "$manifest")" -maxdepth 1 -type f \
                \( -iname 'licen[sc]e*' -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \) |
                sort | while IFS= read -r file; do printf '\n'; cat "$file"; done
        done
} > target/licenses.txt
echo "target/licenses.txt: $(grep -c '^==== ' target/licenses.txt) crates"
