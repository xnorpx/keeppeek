use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const WEBRTC_PROTO_OUTPUT_FILE: &str = "keeppeek.webrtc.v1.rs";
const WEBRTC_PROTO_STAMP_FILE: &str = "keeppeek.webrtc.v1.rs.sha256";
const WEBRTC_PROTO_SKIP_DEBUG: &[&str] = &[
    ".keeppeek.webrtc.v1.VerifyAdministratorBearer",
    ".keeppeek.webrtc.v1.IssuedShareGrant",
    ".keeppeek.webrtc.v1.AdministratorBrowserStart",
    ".keeppeek.webrtc.v1.AppendConfigurationRestoreVerification",
];

fn main() -> io::Result<()> {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("Cargo must set CARGO_MANIFEST_DIR"),
    );
    let api_dir = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("keeppeek-proto must live under crates/")
        .join("api");
    let proto_path = api_dir.join("webrtc.proto");
    println!("cargo:rerun-if-changed={}", proto_path.display());

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR"));
    let generated_path = out_dir.join(WEBRTC_PROTO_OUTPUT_FILE);
    let stamp_path = out_dir.join(WEBRTC_PROTO_STAMP_FILE);
    let expected_stamp = compute_protobuf_stamp(&proto_path)?;
    if generated_path.is_file()
        && fs::read_to_string(&stamp_path)
            .map(|stored| stored.trim() == expected_stamp)
            .unwrap_or(false)
    {
        return Ok(());
    }

    let protoc = protoc_bin_vendored::protoc_bin_path()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let mut prost_config = prost_build::Config::new();
    prost_config.protoc_executable(protoc);
    prost_config.skip_debug(WEBRTC_PROTO_SKIP_DEBUG);
    prost_config.compile_protos(&[&proto_path], &[&api_dir])?;
    fs::write(stamp_path, expected_stamp)
}

fn compute_protobuf_stamp(proto_path: &Path) -> io::Result<String> {
    let proto_bytes = fs::read(proto_path)?;
    let mut hasher = Sha256::new();
    hasher.update(b"prost-build-v1\0");
    for item in WEBRTC_PROTO_SKIP_DEBUG {
        hasher.update(item.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(&proto_bytes);
    Ok(encode_lower_hex(hasher.finalize()))
}

fn encode_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(HEX[(byte >> 4) as usize]));
        output.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    output
}
