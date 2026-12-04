#!/usr/bin/env bash
# Compare a package's SHA-256 with what the crates.io index has for its version.
#
#   check <version> <sha256>    before an upload: writes published=true when the index has the
#                               version with this checksum, and published=false when the crate
#                               lacks the version. Fails on another checksum, on an unreadable
#                               index, and while crates.io has no warded-server at all, which only
#                               the owner's first upload can create.
#   confirm <version> <sha256>  after an upload: waits for the version to appear with this
#                               checksum, and fails on another one.
#
# Environment: GITHUB_OUTPUT for check, and GITHUB_STEP_SUMMARY if set.
set -euo pipefail

crate=warded-server
index_url=https://index.crates.io/wa/rd/$crate
first_version=https://github.com/viell-dev/slop-warded-server/blob/main/internals/release.md#the-first-version

(($# == 3)) || { echo "Usage: release-index.sh check|confirm <version> <sha256>" >&2; exit 2; }
mode=$1
version=$2
local_checksum=$3
[[ "$local_checksum" =~ ^[0-9a-f]{64}$ ]] || { echo "Invalid package checksum" >&2; exit 1; }

index_body="$(mktemp)"
trap 'rm -f -- "$index_body"' EXIT

# Writes an outcome to the log, on standard error with --error, and to the run's summary.
report() {
    if [[ "$1" == --error ]]; then
        shift
        echo "$*" >&2
    else
        echo "$*"
    fi
    if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
        echo "$*" >> "$GITHUB_STEP_SUMMARY"
    fi
}

# Prints the version's checksum, "missing" when the crate lacks the version, or "absent" when the
# index has no file for the crate, which means crates.io has no crate of that name.
index_checksum() {
    local status
    status="$(curl --silent --show-error --connect-timeout 10 --max-time 30 --retry "$curl_retries" \
        --user-agent warded-server-release --header 'Cache-Control: no-cache' \
        --output "$index_body" --write-out '%{http_code}' "$index_url")" ||
        return 1
    case "$status" in
        404) echo absent ;;
        200)
            jq -ers --arg crate "$crate" --arg version "$version" '
                if length == 0 or any(.[];
                        if type != "object" then true
                        else .name != $crate or (.vers | type) != "string" or
                             (.cksum | type) != "string" or
                             (.cksum | test("^[0-9a-f]{64}$") | not)
                        end) then
                    error("invalid \($crate) index response")
                else
                    map(select(.vers == $version)) |
                    if length == 0 then "missing"
                    elif length == 1 then .[0].cksum
                    else error("duplicate \($crate) version in the index")
                    end
                end
            ' "$index_body"
            ;;
        *) echo "crates.io sparse index returned HTTP $status" >&2; return 1 ;;
    esac
}

# Confirm mode retries in its own loop, so curl does not retry there. Its 18 reads of at most 30 s
# and the waits between them take at most about 10.5 minutes. That leaves the rest of the publish
# job's 20-minute limit for checkout, toolchain, packaging and upload, which normally take a few.
case "$mode" in
    check) attempts=1 curl_retries=2 ;;
    confirm) attempts=18 curl_retries=0 ;;
    *) echo "Expected check or confirm" >&2; exit 2 ;;
esac

for ((attempt = 1; attempt <= attempts; attempt++)); do
    # The check before uploading fails closed. After an upload, a read failure only means "not
    # yet": the loop retries, and a different checksum still fails.
    if ! published_checksum="$(index_checksum)"; then
        echo "Could not read the crates.io index" >&2
        [[ "$mode" == confirm ]] || exit 1
        published_checksum=missing
    fi
    case "$published_checksum" in
        absent | missing) ;;
        "$local_checksum")
            report "Verified $crate $version at crates.io with SHA-256 $published_checksum"
            if [[ "$mode" == check ]]; then
                echo 'published=true' >> "$GITHUB_OUTPUT"
            fi
            exit 0
            ;;
        *)
            report --error "$crate $version already has a different checksum: $published_checksum"
            exit 1
            ;;
    esac
    if [[ "$mode" == check ]]; then
        if [[ "$published_checksum" == absent ]]; then
            # Trusted Publishing is configured on an existing crate, so it cannot create one.
            message="crates.io has no $crate yet, and nothing was uploaded. The owner uploads"
            message+=" the first version, whose package has SHA-256 $local_checksum, as"
            message+=" $first_version describes. Then run this workflow again to verify it."
            report --error "$message"
            exit 1
        fi
        echo "$crate $version is absent from the index"
        echo 'published=false' >> "$GITHUB_OUTPUT"
        exit 0
    fi
    if ((attempt < attempts)); then
        sleep 5
    fi
done

report --error "$crate $version did not appear in a readable index after publishing"
exit 1
