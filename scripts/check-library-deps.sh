#!/usr/bin/env bash
# What the `pgmig` library pulls in, for a service that links it with its own database connection
# and TLS (README, "Library for services"):
#   - with `default-features = false` there is no TLS stack of its own: no rustls, ring,
#     tokio-rustls or webpki-roots;
#   - in no configuration does `aws-lc-rs` / `aws-lc-sys` (or OpenSSL) enter the tree: a service on
#     rustls with `ring` must not get a second crypto provider from pgmig.
# Each check fails when `cargo tree -i <crate>` finds the crate, and names the configuration.
set -euo pipefail

status=0

# absent <description> <crate> <cargo tree selection...>
absent() {
  local what=$1 crate=$2
  shift 2
  if cargo tree --locked -e normal,build "$@" -i "$crate" >/dev/null 2>&1; then
    echo "error: $crate is in the tree of $what; expected nothing." >&2
    echo "  see it with: cargo tree --locked -e normal,build $* -i $crate" >&2
    echo "  fix: pgmig's TLS stack belongs behind the \`tls\` feature of pgmig-conn and pgmig, and aws-lc stays out of every configuration" >&2
    status=1
  fi
}

for crate in aws-lc-rs aws-lc-sys openssl-sys; do
  absent "pgmig, default features" "$crate" -p pgmig
  absent "pgmig, no default features" "$crate" -p pgmig --no-default-features
  absent "pgmig with the shadow feature" "$crate" -p pgmig --features shadow
  absent "the workspace, all features" "$crate" --workspace --all-features
done

for crate in rustls ring tokio-rustls webpki-roots; do
  absent "pgmig, no default features" "$crate" -p pgmig --no-default-features
  absent "pgmig-conn, no default features" "$crate" -p pgmig-conn --no-default-features
done

exit "$status"
