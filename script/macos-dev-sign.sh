#!/usr/bin/env bash
# Sign local macOS builds of Foil with a self-signed identity.
#
# Unsigned debug builds get a new code identity on every build, so macOS asks for
# Keychain access again after each rebuild. Signing with one local certificate keeps
# the designated requirement (bundle identifier + certificate hash) stable, so an
# "Always Allow" answer survives rebuilds. The certificate is not trusted by
# Gatekeeper and cannot be used to distribute Foil.
set -euo pipefail

IDENTITY="Foil Development (local)"
IDENTIFIER="com.devonlyian.foil.dev"
KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BINARY="${ROOT}/target/debug/foil-app"

usage() {
    cat <<EOF
Usage: script/macos-dev-sign.sh <command>

Commands:
  setup    Create the "${IDENTITY}" signing identity in the login keychain (once).
  sign     Sign target/debug/foil-app (or the path given) with that identity.
  run      Build foil-app, sign it and run it. Extra arguments go to foil-app.
  status   Show whether the identity exists and how the debug binary is signed.
  remove   Delete the identity from the login keychain.

The first signed launch asks for Keychain access once; choose "Always Allow".
EOF
}

require_macos() {
    if [[ "$(uname -s)" != "Darwin" ]]; then
        echo "error: this script only applies to macOS." >&2
        exit 1
    fi
}

identity_hash() {
    # Self-signed identities are untrusted, so list all matches, not only valid ones.
    security find-identity -p codesigning "${KEYCHAIN}" 2>/dev/null |
        awk -v name="\"${IDENTITY}\"" 'index($0, name) { print $2; exit }'
}

allow_codesign() {
    # "Always Allow" alone is not enough on current macOS: the private key's partition
    # list must also admit codesign. Changing it needs the login keychain password,
    # which `security` asks for on this terminal.
    echo "Enter your login keychain password so codesign can use the key without asking."
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -l "${IDENTITY}" \
        "${KEYCHAIN}" >/dev/null
}

setup() {
    if [[ -n "$(identity_hash)" ]]; then
        echo "Identity \"${IDENTITY}\" already exists."
        allow_codesign
        return
    fi
    local work
    work="$(mktemp -d)"
    chmod 700 "${work}"
    trap 'rm -rf "${work}"' RETURN
    cat >"${work}/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = ${IDENTITY}
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
        -keyout "${work}/key.pem" -out "${work}/cert.pem" -config "${work}/cert.cnf" 2>/dev/null
    local password
    password="$(openssl rand -hex 16)"
    openssl pkcs12 -export -inkey "${work}/key.pem" -in "${work}/cert.pem" \
        -name "${IDENTITY}" -out "${work}/identity.p12" -passout "pass:${password}"
    security import "${work}/identity.p12" -k "${KEYCHAIN}" -P "${password}" -T /usr/bin/codesign >/dev/null
    allow_codesign
    echo "Created \"${IDENTITY}\" ($(identity_hash)) in the login keychain."
    echo "It is used only for local builds and is not added to any trust settings."
}

sign() {
    local target="${1:-${BINARY}}"
    if [[ -z "$(identity_hash)" ]]; then
        echo "error: identity \"${IDENTITY}\" not found. Run: script/macos-dev-sign.sh setup" >&2
        exit 1
    fi
    if [[ ! -f "${target}" ]]; then
        echo "error: ${target} does not exist. Build it first." >&2
        exit 1
    fi
    codesign --force --sign "$(identity_hash)" --keychain "${KEYCHAIN}" \
        --identifier "${IDENTIFIER}" "${target}"
    codesign --verify "${target}"
}

run() {
    (cd "${ROOT}" && cargo build --locked -p foil-gpui --bin foil-app)
    sign "${BINARY}"
    exec "${BINARY}" "$@"
}

status() {
    local hash
    hash="$(identity_hash)"
    if [[ -n "${hash}" ]]; then
        echo "Identity: \"${IDENTITY}\" (${hash})"
    else
        echo "Identity: missing (run setup)"
    fi
    if [[ -f "${BINARY}" ]]; then
        codesign --display --requirements - "${BINARY}" 2>&1 | grep '^designated' ||
            echo "Binary: ${BINARY} has no designated requirement"
    else
        echo "Binary: ${BINARY} not built"
    fi
}

remove() {
    if [[ -z "$(identity_hash)" ]]; then
        echo "Identity \"${IDENTITY}\" does not exist."
        return
    fi
    security delete-identity -c "${IDENTITY}" "${KEYCHAIN}" >/dev/null
    echo "Deleted \"${IDENTITY}\"."
}

require_macos
case "${1:-}" in
setup) setup ;;
sign) shift; sign "$@" ;;
run) shift; run "$@" ;;
status) status ;;
remove) remove ;;
-h | --help | help | "") usage ;;
*)
    usage >&2
    exit 2
    ;;
esac
