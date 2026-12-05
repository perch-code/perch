#!/usr/bin/env bash
# Generate credentials and a private CA for this checkout's local server.
set -euo pipefail
license_file=""
if [[ -n "${BITBUCKET_LICENSE_FILE:-}" ]]; then
    if [[ "$BITBUCKET_LICENSE_FILE" == /* ]]; then
        license_file="$BITBUCKET_LICENSE_FILE"
    else
        license_file="$PWD/$BITBUCKET_LICENSE_FILE"
    fi
fi
cd "$(dirname "$0")"
umask 077
mkdir -p .state
if [[ -f .state/bootstrap/bitbucket.properties ]]; then exit 0; fi

license=$(tr -d '[:space:]' < "${license_file:-timebomb-license.txt}")
if [[ -z "$license" ]]; then
    echo "The Bitbucket license file is empty." >&2
    exit 1
fi

work=$(mktemp -d .state/setup.XXXXXX)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bootstrap"
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -sha256 \
    -subj '/CN=Perch Bitbucket DC fixture CA' -addext basicConstraints=critical,CA:TRUE \
    -addext keyUsage=critical,keyCertSign,cRLSign \
    -keyout "$work/ca.key" -out "$work/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
    -keyout "$work/server.key" -out "$work/server.csr" 2>/dev/null
cat > "$work/extensions" <<'EXT'
basicConstraints=critical,CA:FALSE
subjectAltName=IP:127.0.0.1,DNS:localhost
extendedKeyUsage=serverAuth
keyUsage=critical,digitalSignature,keyEncipherment
EXT
openssl x509 -req -in "$work/server.csr" -CA "$work/ca.pem" -CAkey "$work/ca.key" \
    -CAcreateserial -days 825 -sha256 -out "$work/server.pem" -extfile "$work/extensions" 2>/dev/null
openssl pkcs12 -export -name tomcat -in "$work/server.pem" -inkey "$work/server.key" \
    -certfile "$work/ca.pem" -out "$work/bootstrap/server.p12" -passout pass:changeit
openssl rand -hex 24 > "$work/password"

cat > "$work/bootstrap/bitbucket.properties" <<PROPERTIES
setup.displayName=Perch Bitbucket DC
setup.baseUrl=https://127.0.0.1:7990
setup.license=$license
setup.sysadmin.username=perch
setup.sysadmin.displayName=Perch Developer
setup.sysadmin.emailAddress=perch@example.invalid
setup.sysadmin.password=$(cat "$work/password")
server.ssl.enabled=true
server.scheme=https
server.secure=true
server.ssl.key-store=/var/atlassian/application-data/bitbucket/shared/server.p12
server.ssl.key-store-type=PKCS12
server.ssl.key-store-password=changeit
PROPERTIES
mv "$work/ca.pem" "$work/password" "$work/bootstrap" .state/
