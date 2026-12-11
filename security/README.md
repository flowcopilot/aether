# Dependency security and validation

The workspace lock selects rustls 0.23.46, rustls-webpki 0.103.16,
rustls-platform-verifier 0.7.1, webpki-roots 1.0.11, and
webpki-root-certs 1.0.11. It includes noq-proto 1.6.0 and quinn-proto 0.11.19.

The hub lock selects Bandit 1.14.1 and Thousand Island 1.6.0.

## Relay dependency lock

`Dockerfile.relay` builds iroh-relay 1.6.0 from the published source archive.
Docker checks the archive against the SHA-256 in `Dockerfile.relay`.
The build then replaces the published lock with `security/iroh-relay.Cargo.lock`
and uses `--locked`. The workspace lock does not control the relay.

Both Cargo locks select rustls 0.23.46, rustls-platform-verifier 0.7.1,
aws-lc-rs 1.19.0, and aws-lc-sys 0.47.0. The relay lock selects
rustls-webpki 0.103.17, webpki-roots 1.0.12, and webpki-root-certs 1.0.12.
It includes noq-proto 1.6.0 but not quinn-proto. Check both locks separately.

To refresh the relay lock:

1. Download the published archive from the URL in `Dockerfile.relay` into a temporary directory.
2. Verify its SHA-256 against the Dockerfile and the crates.io release record.
3. Extract the archive and copy `security/iroh-relay.Cargo.lock` over its `Cargo.lock`.
4. Run targeted `cargo update -p PACKAGE --precise VERSION` commands in the extracted directory.
5. Build with `cargo install --path . --features server --locked --root ./target/relay-check` and check advisories for the resulting lock.
6. Copy the validated lock back to `security/iroh-relay.Cargo.lock`.

## Remaining validation and rollout

Rebuild the hub, relay, and protocol test images with fresh base images and
without cached package layers. The Dockerfiles install Debian
`ca-certificates` and `openssl` packages.
Record the installed package versions and confirm the applicable Debian security
fixes before rollout. A successful package install alone does not prove that a
TLS verifier rejects the compromised intermediates.

Run `mix deps.get`, `mix hex.audit`, and `mix test` with the Elixir and Erlang
versions in `mise.toml`.

After image validation, repeat the direct, relay, and managed relay protocol
proofs in an isolated environment. Test the actual application TLS paths,
including the relay's platform verifier and ACME client. Roll out rebuilt
binaries and images only through the normal deployment process.

## Cloudflare account checks

Tracked files contain Cloudflare documentation references, but no cloudflared
pin, Wrangler deployment, or Cloudflare Container configuration. If a deployed
hub uses Cloudflare, its owner must review custom origin certificates and
uploaded mTLS trust separately. Any external cloudflared deployment needs
2026.10.2 or later. Any customer Container or Sandbox needs its own dependency
and trust-store check, followed by a rebuild when affected.

Cloudflare's managed service changes do not establish the safety of customer
runtime trust. No compatibility date change is required by this incident.
This update does not change account TLS settings or deployed certificates.

Sources:

- [Rust certificate verifier advisory](https://rustsec.org/advisories/RUSTSEC-2026-0382.html)
- [Workspace root update](https://github.com/rustls/webpki-roots/releases/tag/v%2F1.0.11)
- [Relay root update](https://github.com/rustls/webpki-roots/releases/tag/v%2F1.0.12)
- [Bandit HTTP/2 advisory](https://github.com/mtrudel/bandit/security/advisories/GHSA-69m6-wcv4-rwcf)
- [Bandit host validation advisory](https://github.com/mtrudel/bandit/security/advisories/GHSA-v53v-9hvg-37jf)
- [iroh-relay 1.6.0 release record](https://crates.io/api/v1/crates/iroh-relay/1.6.0)
- [Cloudflare customer actions](https://blog.cloudflare.com/emudhra-certificate-compromise/)
