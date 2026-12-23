# Computer Use Extension Atlas

## Purpose

`codex-rs/ext/computer-use/` owns the fork-specific Computer Use extension crate,
its MCP sidecar implementation, and the bounded proprietary payload
metadata under `vendor/openai/`.

`src/session.rs` owns the private display and its viewer lifetime. `src/viewer.rs` owns loopback admission, streaming and control grants. `src/viewer/` contains the native X11 client and the embedded browser assets. Keep human input out of MCP results, Sky commands and logs. See the [operator flow](../../../docs/cooldex-runtime.md#watch-or-control-a-computer-use-desktop).

`src/extension.rs` reads the thread's ready MCP client for `/viewers`. `src/server.rs` serves the private status resource from `src/runtime.rs` without starting or replacing a desktop. The shared payloads are in `../../protocol/src/computer_use.rs`.

## Durable rules

- Keep new runtime behavior out of `codex-core`.
- Reuse the existing extension-api MCP contribution seam and app-server
  extension installation seam instead of creating a parallel owner.
- `vendor/openai/PROVENANCE.json` is the canonical vendored-payload manifest.
  Change vendored bytes only after exact hash/size verification against the
  approved source frontier, and update the manifest in the same change.
- Keep unit tests in dedicated `*_tests.rs` files. Keep host/Xvfb smoke tests in
  integration tests or ignored host-capability targets, not inline unit tests.
