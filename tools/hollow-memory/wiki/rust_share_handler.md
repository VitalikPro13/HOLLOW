# Rust Share Handler (REMOVED)

Hollow Share (`node/share_handler.rs`, `api/share.rs`, the `share:{root}` swarm rooms, the
STUN-only share data channel, `shares/`) was removed in Nov 2026 (tmp7 item 13, Vitalik
Nov 27): it failed behind strict NATs, showed every peer's address to the swarm, and large
files are meant for Storage Nodes. Since then:

- A file over 34 MB is refused at send (Dart notice, `FileTransferNotifier.sendFile`, Rust
  `handle_send_file`) and at every header arm (`header_size_refused`).
- An older client's share frames and `rtc_share_*` signals fail to parse; its `share_ref`
  on a FileHeader is ignored, so the header is judged by its size.
- The boot sweep erases `shares/` and unfinished `vault_cache/{64hex}.partial` downloads
  with their at-rest keys (`at_rest::erase_retired_share_files`); the schema drops the
  `shares` and `share_chunks` tables and empties `files.share_ref_json`.
- `safe_file_name` / `is_inert_file_name` now live in `node/file_name.rs`.

Gates: wiki `security_write_gates` §81. The old design (manifest, link codec, sealed control
lane, seeding) is in git history before the removal.
