# Dahua

Plain-Rust Dahua HTTP CGI requests, Digest authentication, configuration record
decoders, and streaming multipart event parsing. The protocol core is Sans-I/O.
It accepts request descriptions, challenge headers, caller-supplied nonces, and
byte slices without opening sockets or spawning background tasks.

The optional `ureq` feature, enabled by default, exposes `dahua::blocking::Client`
for bounded blocking HTTP requests, JPEG snapshots, multipart event streams, and
separate-connection talkback audio uploads.
