#!/usr/bin/env bash
# Fetch the per-device test fixtures that fixtures.json pins.
#
# Usage:
#   bash scripts/fetch_test_fixtures.sh                    # all devices
#   bash scripts/fetch_test_fixtures.sh sony-ilce-6700     # one device
#   bash scripts/fetch_test_fixtures.sh 'sony-*'           # a glob over the slugs
#
# Each device is a tarball on a GitHub Release, pinned by version and sha256. A
# tarball is unpacked once into a cache that every checkout shares, and each
# checkout links to it:
#
#   ~/.cache/rawshift-fixtures/<sha256>/{test_data,test_fixtures}/<Make>/<Model>
#
# RAWSHIFT_FIXTURES_CACHE names another cache directory. A pin that is already
# cached needs no network. Anything else that goes wrong is an error: a pin that
# is not known, cannot be downloaded, does not match its hash, or was withdrawn.

set -euo pipefail

PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="${PROJECT_ROOT}/fixtures.json"
CACHE="${RAWSHIFT_FIXTURES_CACHE:-${HOME}/.cache/rawshift-fixtures}"

die() {
    echo "ERROR: $*" >&2
    exit 1
}

sha256_of() {
    if command -v sha256sum >/dev/null; then
        sha256sum < "$1" | cut -d' ' -f1
    else
        shasum -a 256 < "$1" | cut -d' ' -f1
    fi
}

# The JSON files are piped in on stdin rather than passed as a path: on Git Bash
# (Windows CI) the path is an MSYS one that native Python cannot open. Native
# Python also ends its lines with CRLF there, hence `tr`.
json_lines() {
    python3 -c "$1" | tr -d '\r'
}

[[ -f "${MANIFEST}" ]] || die "${MANIFEST} not found"
REPO="$(json_lines 'import json, sys; print(json.load(sys.stdin)["repo"])' < "${MANIFEST}")"
DEVICES="$(json_lines '
import json, sys
for slug, d in sorted(json.load(sys.stdin)["devices"].items()):
    print(slug, d["version"], d["sha256"], d["make"], d["model"], sep="\t")
' < "${MANIFEST}")"

mkdir -p "${CACHE}"
WORK="$(mktemp -d "${CACHE}/.work.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT

# ---------------------------------------------------------------------------
# Withdrawn fixtures
# ---------------------------------------------------------------------------
# The fixtures repository lists every tarball withdrawn for licence or privacy
# reasons. Those leave the cache here and are never unpacked again. Offline, the
# last list seen still applies.
WITHDRAWN_LIST="${CACHE}/withdrawn.json"
LIST_IS_CURRENT=false
if curl -fsSL --retry 3 --retry-max-time 30 --connect-timeout 5 --max-time 30 \
    -o "${WORK}/withdrawn.json" \
    "https://raw.githubusercontent.com/${REPO}/HEAD/withdrawn.json"; then
    mv -f "${WORK}/withdrawn.json" "${WITHDRAWN_LIST}"
    LIST_IS_CURRENT=true
else
    echo "Could not refresh the list of withdrawn fixtures; using the last one seen."
fi

WITHDRAWN=""
if [[ -f "${WITHDRAWN_LIST}" ]]; then
    WITHDRAWN="$(json_lines '
import json, re, sys
for f in json.load(sys.stdin)["files"]:
    if re.fullmatch("[0-9a-f]{64}", f["sha256"]):
        print(f["sha256"])
' < "${WITHDRAWN_LIST}")"
fi
for sha in ${WITHDRAWN}; do
    if [[ -e "${CACHE}/${sha}" ]]; then
        echo "Removing withdrawn fixture ${sha} from the cache."
        rm -rf "${CACHE:?}/${sha}"
    fi
done

# ---------------------------------------------------------------------------
# Fetch and link
# ---------------------------------------------------------------------------
# Downloads, checks, and unpacks one tarball into the cache. The rename at the
# end means that a cache entry which exists is complete.
download() {
    local slug="$1" version="$2" sha="$3"
    local tarball="rawshift-fixtures-${slug}-v${version}.tar.gz"
    local url="https://github.com/${REPO}/releases/download/device/${slug}/v${version}/${tarball}"
    local unpacked="${WORK}/${sha}" actual

    "${LIST_IS_CURRENT}" || die "[${slug}] not cached, and the withdrawn list is unreachable"
    echo "  [${slug}] downloading v${version}"
    curl -fsSL --retry 3 --connect-timeout 15 -o "${WORK}/${tarball}" "${url}" \
        || die "[${slug}] could not download ${url}"
    actual="$(sha256_of "${WORK}/${tarball}")"
    [[ "${actual}" == "${sha}" ]] \
        || die "[${slug}] ${tarball} has sha256 ${actual}, but fixtures.json pins ${sha}"

    mkdir "${unpacked}"
    tar -xzf "${WORK}/${tarball}" -C "${unpacked}"
    rm -f "${WORK}/${tarball}"
    if [[ ! -d "${CACHE}/${sha}" ]]; then
        mv "${unpacked}" "${CACHE}/"
        # Had another checkout won the race, `mv` would have nested this copy.
        rm -rf "${CACHE:?}/${sha}/${sha}"
    fi
}

fetch() {
    local slug="$1" version="$2" sha="$3" make="$4" model="$5" tree link

    # Whatever happens next, no stale version stays linked.
    for tree in test_data test_fixtures; do
        rm -rf "${PROJECT_ROOT:?}/${tree}/${make}/${model}"
    done

    if grep -qxF "${sha}" <<<"${WITHDRAWN}"; then
        die "[${slug}] v${version} was withdrawn; pin a newer version in fixtures.json"
    fi
    if [[ -d "${CACHE}/${sha}" ]]; then
        echo "  [${slug}] v${version} is cached"
    else
        download "${slug}" "${version}" "${sha}"
    fi

    # Where Git Bash cannot make symlinks, `ln -s` copies instead.
    for tree in test_data test_fixtures; do
        link="${PROJECT_ROOT}/${tree}/${make}/${model}"
        [[ -d "${CACHE}/${sha}/${tree}/${make}/${model}" ]] \
            || die "[${slug}] v${version} holds no ${tree}/${make}/${model}"
        mkdir -p "$(dirname "${link}")"
        ln -s "${CACHE}/${sha}/${tree}/${make}/${model}" "${link}"
    done
}

[[ $# -gt 0 ]] || set -- '*'

echo "Test fixtures from ${REPO}, cached in ${CACHE}:"
for pattern in "$@"; do
    matched=false
    while IFS=$'\t' read -r slug version sha make model; do
        # Unquoted on purpose: the argument is a glob.
        # shellcheck disable=SC2053
        [[ "${slug}" == ${pattern} ]] || continue
        matched=true
        fetch "${slug}" "${version}" "${sha}" "${make}" "${model}"
    done <<<"${DEVICES}"
    "${matched}" || die "no device in fixtures.json matches '${pattern}'"
done
echo "Test fixtures ready."
