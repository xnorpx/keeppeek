//! Authenticated hybrid E2EE (X25519 + HKDF-SHA256 + AES-256-GCM) for push notifications.
//!
//! Each event derives a fresh ephemeral X25519 key and combines ephemeral and static NVR
//! Diffie-Hellman secrets so paired devices verify sender authenticity without relay access.

use std::{fmt, io::Cursor, path::Path};

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    agreement::{PrivateKey, UnparsedPublicKey, X25519, agree},
    digest::{Context, SHA256},
    hkdf::{HKDF_SHA256, KeyType, Salt},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use image::{ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Raw key byte length for X25519 private and public keys.
pub const X25519_KEY_BYTES: usize = 32;
/// Truncated SHA-256 recipient identifier length in bytes.
pub const KEY_ID_BYTES: usize = 8;
/// Maximum number of paired E2EE recipient devices per NVR.
pub const MAX_E2EE_RECIPIENTS: usize = 8;
/// Maximum raw JPEG bytes allowed inside an encrypted blob payload (48 KiB).
pub const MAX_SNAPSHOT_JPEG_BYTES: usize = 48 * 1_024;
/// Maximum decoded encrypted blob bytes (`12` nonce + `49_152` JPEG + `16` GCM tag).
pub const MAX_ENCRYPTED_BLOB_RAW_BYTES: usize = 12 + MAX_SNAPSHOT_JPEG_BYTES + 16;
/// Maximum base64url length of the APNs metadata envelope.
pub const MAX_ENVELOPE_B64_BYTES: usize = 2_048;

const ENVELOPE_VERSION: u8 = 0x02;
const ENVELOPE_FLAGS: u8 = 0x00;
const DEK_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const WRAPPED_DEK_BYTES: usize = DEK_BYTES + TAG_BYTES;
const RECIPIENT_ENTRY_BYTES: usize = KEY_ID_BYTES + WRAPPED_DEK_BYTES;
const META_PAD_UNIT: usize = 128;
const META_MIN_PADDED_BYTES: usize = 256;
const META_MAX_PADDED_BYTES: usize = 1_024;
const BLOB_ID_BYTES: usize = 16;
const FETCH_TOKEN_BYTES: usize = 32;
const AAD_DOMAIN: &[u8] = b"keeppeek.push.e2ee.v2\0";
const WRAP_INFO_PREFIX: &[u8] = b"keeppeek.push.e2ee.v2.wrap";
const META_INFO: &[u8] = b"keeppeek.push.e2ee.v2.meta";
const BLOB_INFO: &[u8] = b"keeppeek.push.e2ee.v2.blob";
const MAX_SOURCE_IMAGE_BYTES: u64 = 8 * 1_024 * 1_024;
const MAX_SOURCE_DIMENSION: u32 = 8_192;
const MAX_SOURCE_DECODE_ALLOC_BYTES: u64 = 64 * 1_024 * 1_024;
const TRIAL_DH_PRIV: [u8; X25519_KEY_BYTES] = [0x42; X25519_KEY_BYTES];

const _: () = {
    assert!(WRAPPED_DEK_BYTES == 48);
    assert!(RECIPIENT_ENTRY_BYTES == 56);
    assert!(MAX_ENCRYPTED_BLOB_RAW_BYTES <= 49_200);
    assert!(AAD_DOMAIN.len() == 22);
    let max_raw_envelope = 35
        + MAX_E2EE_RECIPIENTS * RECIPIENT_ENTRY_BYTES
        + NONCE_BYTES
        + META_MAX_PADDED_BYTES
        + TAG_BYTES;
    assert!(max_raw_envelope.div_ceil(3) * 4 <= MAX_ENVELOPE_B64_BYTES);
};

struct FixedOkmLen(usize);

impl KeyType for FixedOkmLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// Static X25519 private key held by the NVR in `secrets.toml`.
pub struct NvrE2eePrivateKey {
    raw: Zeroizing<[u8; X25519_KEY_BYTES]>,
    public_key: [u8; X25519_KEY_BYTES],
}

impl fmt::Debug for NvrE2eePrivateKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NvrE2eePrivateKey")
            .field("public_key_b64", &encode_b64url(&self.public_key))
            .finish()
    }
}

impl NvrE2eePrivateKey {
    /// Generates a fresh random NVR X25519 static keypair.
    pub fn generate() -> anyhow::Result<Self> {
        let mut raw = Zeroizing::new([0_u8; X25519_KEY_BYTES]);
        aws_lc_rs::rand::fill(&mut *raw)
            .map_err(|_| anyhow::anyhow!("failed to generate E2EE random key"))?;
        Self::from_raw_bytes(*raw)
    }

    /// Reconstructs the keypair from 32 raw X25519 private key bytes.
    pub fn from_raw_bytes(bytes: [u8; X25519_KEY_BYTES]) -> anyhow::Result<Self> {
        let priv_key = PrivateKey::from_private_key(&X25519, &bytes)
            .map_err(|_| anyhow::anyhow!("invalid X25519 private key bytes"))?;
        let pub_bytes = priv_key
            .compute_public_key()
            .map_err(|_| anyhow::anyhow!("failed to derive X25519 public key"))?;
        let public_key: [u8; X25519_KEY_BYTES] = pub_bytes
            .as_ref()
            .try_into()
            .map_err(|_| anyhow::anyhow!("unexpected X25519 public key length"))?;
        Ok(Self {
            raw: Zeroizing::new(bytes),
            public_key,
        })
    }

    /// Parses a URL-safe base64 no-pad encoded 32-byte X25519 private key.
    pub fn parse_b64url(encoded: &str) -> anyhow::Result<Self> {
        let raw = decode_fixed_b64url::<X25519_KEY_BYTES>(encoded.trim(), "E2EE private key")?;
        Self::from_raw_bytes(raw)
    }

    /// Encodes the raw private key as URL-safe base64 no-pad for `secrets.toml`.
    pub fn to_b64url(&self) -> Zeroizing<String> {
        Zeroizing::new(encode_b64url(self.raw.as_slice()))
    }

    /// Returns the 32-byte X25519 public key.
    pub const fn public_key_bytes(&self) -> &[u8; X25519_KEY_BYTES] {
        &self.public_key
    }

    /// Returns the URL-safe base64 no-pad X25519 public key.
    pub fn public_key_b64url(&self) -> String {
        encode_b64url(&self.public_key)
    }

    fn as_private_key(&self) -> anyhow::Result<PrivateKey> {
        PrivateKey::from_private_key(&X25519, self.raw.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid X25519 private key"))
    }
}

/// Paired recipient device X25519 public key and derived 8-byte key identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct E2eeRecipient {
    pub key_id: [u8; KEY_ID_BYTES],
    pub public_key: [u8; X25519_KEY_BYTES],
}

impl E2eeRecipient {
    /// Parses a URL-safe base64 no-pad X25519 public key and rejects low-order points.
    pub fn from_public_key_b64url(encoded: &str) -> anyhow::Result<Self> {
        let public_key =
            decode_fixed_b64url::<X25519_KEY_BYTES>(encoded.trim(), "E2EE public key")?;
        // Trial agreement rejects the all-zero and other low-order Curve25519 points.
        let _ = x25519_dh(&TRIAL_DH_PRIV, &public_key)
            .map_err(|_| anyhow::anyhow!("invalid or low-order X25519 public key"))?;
        Ok(Self {
            key_id: derive_key_id(&public_key),
            public_key,
        })
    }

    /// Returns the 16-char lowercase hex representation of `key_id`.
    pub fn key_id_hex(&self) -> String {
        encode_hex(&self.key_id)
    }

    /// Returns the URL-safe base64 no-pad representation of `public_key`.
    pub fn public_key_b64url(&self) -> String {
        encode_b64url(&self.public_key)
    }
}

/// Encrypted descriptor embedded inside metadata when an optional JPEG blob is attached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct E2eeBlobDescriptor {
    pub id: String,
    pub token: String,
    pub sha256: String,
    pub mime: String,
}

/// Plaintext metadata JSON sealed inside the APNs `enc` envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct E2eeMetadataPlaintext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    pub occurred_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<E2eeBlobDescriptor>,
}

/// Ephemeral encrypted JPEG payload uploaded alongside a v2 push signal.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedPushBlob {
    pub blob_id: String,
    pub token_sha256_hex: String,
    pub encrypted_blob_b64url: String,
}

impl fmt::Debug for SealedPushBlob {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SealedPushBlob")
            .field("blob_id", &self.blob_id)
            .field("encrypted_len", &self.encrypted_blob_b64url.len())
            .finish_non_exhaustive()
    }
}

/// Complete sealed v2 push payload ready for relay wire encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedPushPayload {
    pub enc_b64url: String,
    pub blob: Option<SealedPushBlob>,
}

/// Explicit randomness inputs used by deterministic cross-language test vectors.
struct SealRandomness {
    eph_priv: Zeroizing<[u8; X25519_KEY_BYTES]>,
    dek: Zeroizing<[u8; DEK_BYTES]>,
    meta_nonce: [u8; NONCE_BYTES],
    blob_nonce: [u8; NONCE_BYTES],
    blob_id: [u8; BLOB_ID_BYTES],
    fetch_token: Zeroizing<[u8; FETCH_TOKEN_BYTES]>,
}

impl SealRandomness {
    fn generate() -> anyhow::Result<Self> {
        let mut eph_priv = Zeroizing::new([0_u8; X25519_KEY_BYTES]);
        let mut dek = Zeroizing::new([0_u8; DEK_BYTES]);
        let mut meta_nonce = [0_u8; NONCE_BYTES];
        let mut blob_nonce = [0_u8; NONCE_BYTES];
        let mut blob_id = [0_u8; BLOB_ID_BYTES];
        let mut fetch_token = Zeroizing::new([0_u8; FETCH_TOKEN_BYTES]);
        for buf in [
            eph_priv.as_mut_slice(),
            dek.as_mut_slice(),
            meta_nonce.as_mut_slice(),
            blob_nonce.as_mut_slice(),
            blob_id.as_mut_slice(),
            fetch_token.as_mut_slice(),
        ] {
            aws_lc_rs::rand::fill(buf)
                .map_err(|_| anyhow::anyhow!("failed to generate E2EE random bytes"))?;
        }
        if blob_id.iter().all(|byte| *byte == 0) {
            blob_id[0] = 1;
        }
        Ok(Self {
            eph_priv,
            dek,
            meta_nonce,
            blob_nonce,
            blob_id,
            fetch_token,
        })
    }
}

/// Common context bound into every AEAD tag of a sealed v2 notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PushAadContext {
    pub nvr_id: [u8; 16],
    pub cloud_event_id: [u8; 16],
    pub issued_at: i64,
}

/// Seals push metadata and optional JPEG bytes using fresh CSPRNG randomness.
pub fn seal_push_payload(
    nvr_key: &NvrE2eePrivateKey,
    recipients: &[E2eeRecipient],
    context: PushAadContext,
    metadata: &E2eeMetadataPlaintext,
    jpeg_bytes: Option<&[u8]>,
) -> anyhow::Result<SealedPushPayload> {
    let randomness = SealRandomness::generate()?;
    seal_push_payload_with_randomness(
        nvr_key,
        recipients,
        context,
        metadata,
        jpeg_bytes,
        &randomness,
    )
}

/// Seals push metadata and optional JPEG bytes with caller-supplied randomness for tests.
fn seal_push_payload_with_randomness(
    nvr_key: &NvrE2eePrivateKey,
    recipients: &[E2eeRecipient],
    context: PushAadContext,
    metadata: &E2eeMetadataPlaintext,
    jpeg_bytes: Option<&[u8]>,
    randomness: &SealRandomness,
) -> anyhow::Result<SealedPushPayload> {
    anyhow::ensure!(
        !recipients.is_empty() && recipients.len() <= MAX_E2EE_RECIPIENTS,
        "E2EE recipient count must be between 1 and {MAX_E2EE_RECIPIENTS}"
    );
    let eph_priv = PrivateKey::from_private_key(&X25519, randomness.eph_priv.as_slice())
        .map_err(|_| anyhow::anyhow!("invalid ephemeral X25519 key"))?;
    let eph_pub: [u8; X25519_KEY_BYTES] = eph_priv
        .compute_public_key()
        .map_err(|_| anyhow::anyhow!("failed to compute ephemeral public key"))?
        .as_ref()
        .try_into()
        .map_err(|_| anyhow::anyhow!("unexpected ephemeral public key length"))?;
    let aad_base = build_aad_base(context);

    let (blob_desc, sealed_blob) = match jpeg_bytes {
        Some(raw_jpeg) => {
            let (desc, blob) = seal_optional_jpeg(&eph_pub, randomness, &aad_base, raw_jpeg)?;
            (Some(desc), Some(blob))
        }
        None => (None, None),
    };

    let mut meta_with_blob = metadata.clone();
    meta_with_blob.blob = blob_desc;
    let padded_meta = encode_padded_metadata(&meta_with_blob)?;
    let meta_key = hkdf_derive::<DEK_BYTES>(&eph_pub, randomness.dek.as_slice(), META_INFO)?;
    let meta_ct_tag = aes_gcm_seal(&meta_key, randomness.meta_nonce, &aad_base, &padded_meta)?;

    let mut envelope = Vec::with_capacity(
        35 + recipients.len() * RECIPIENT_ENTRY_BYTES + NONCE_BYTES + meta_ct_tag.len(),
    );
    envelope.push(ENVELOPE_VERSION);
    envelope.push(ENVELOPE_FLAGS);
    envelope.extend_from_slice(&eph_pub);
    envelope.push(u8::try_from(recipients.len()).expect("recipient count fits in u8"));
    for recipient in recipients {
        let wrapped = wrap_dek_for_recipient(
            nvr_key,
            &randomness.eph_priv,
            &eph_pub,
            recipient,
            &aad_base,
            &randomness.dek,
        )?;
        envelope.extend_from_slice(&recipient.key_id);
        envelope.extend_from_slice(&wrapped);
    }
    envelope.extend_from_slice(&randomness.meta_nonce);
    envelope.extend_from_slice(&meta_ct_tag);

    let enc_b64url = encode_b64url(&envelope);
    anyhow::ensure!(
        enc_b64url.len() <= MAX_ENVELOPE_B64_BYTES,
        "sealed E2EE envelope exceeds {MAX_ENVELOPE_B64_BYTES} base64url bytes"
    );
    Ok(SealedPushPayload {
        enc_b64url,
        blob: sealed_blob,
    })
}

/// Opens a sealed v2 envelope using a recipient private key and expected NVR public key.
pub fn open_push_payload(
    enc_b64url: &str,
    app_priv_bytes: &[u8; X25519_KEY_BYTES],
    nvr_pub_bytes: &[u8; X25519_KEY_BYTES],
    context: PushAadContext,
) -> anyhow::Result<(
    E2eeMetadataPlaintext,
    [u8; DEK_BYTES],
    [u8; X25519_KEY_BYTES],
)> {
    anyhow::ensure!(
        !enc_b64url.is_empty() && enc_b64url.len() <= MAX_ENVELOPE_B64_BYTES,
        "E2EE envelope length out of bounds"
    );
    let raw = URL_SAFE_NO_PAD
        .decode(enc_b64url.as_bytes())
        .map_err(|_| anyhow::anyhow!("invalid base64url E2EE envelope"))?;
    anyhow::ensure!(
        raw.len() >= 35 + RECIPIENT_ENTRY_BYTES + NONCE_BYTES + TAG_BYTES,
        "truncated envelope"
    );
    anyhow::ensure!(raw[0] == ENVELOPE_VERSION, "unsupported envelope version");
    anyhow::ensure!(raw[1] == ENVELOPE_FLAGS, "unsupported envelope flags");
    let count = usize::from(raw[34]);
    anyhow::ensure!(
        (1..=MAX_E2EE_RECIPIENTS).contains(&count),
        "invalid recipient count"
    );
    let entries_end = 35 + count * RECIPIENT_ENTRY_BYTES;
    anyhow::ensure!(
        raw.len() >= entries_end + NONCE_BYTES + TAG_BYTES,
        "truncated envelope body"
    );

    let eph_pub: [u8; X25519_KEY_BYTES] = raw[2..34].try_into().expect("32-byte eph_pub");
    let app_priv = PrivateKey::from_private_key(&X25519, app_priv_bytes)
        .map_err(|_| anyhow::anyhow!("invalid app X25519 private key"))?;
    let app_pub: [u8; X25519_KEY_BYTES] = app_priv
        .compute_public_key()
        .map_err(|_| anyhow::anyhow!("failed to derive app public key"))?
        .as_ref()
        .try_into()
        .expect("32-byte app_pub");
    let target_key_id = derive_key_id(&app_pub);
    let mut wrapped_dek = None;
    for idx in 0..count {
        let start = 35 + idx * RECIPIENT_ENTRY_BYTES;
        if raw[start..start + KEY_ID_BYTES] == target_key_id {
            wrapped_dek = Some(&raw[start + KEY_ID_BYTES..start + RECIPIENT_ENTRY_BYTES]);
            break;
        }
    }
    let wrapped = wrapped_dek.ok_or_else(|| anyhow::anyhow!("recipient key_id not found"))?;
    let aad_base = build_aad_base(context);
    let dek = unwrap_dek(
        app_priv_bytes,
        &app_pub,
        nvr_pub_bytes,
        &eph_pub,
        &target_key_id,
        &aad_base,
        wrapped,
    )?;

    let meta_nonce: [u8; NONCE_BYTES] = raw[entries_end..entries_end + NONCE_BYTES]
        .try_into()
        .expect("12-byte meta nonce");
    let meta_ct_tag = &raw[entries_end + NONCE_BYTES..];
    let meta_key = hkdf_derive::<DEK_BYTES>(&eph_pub, &dek, META_INFO)?;
    let plaintext = aes_gcm_open(&meta_key, meta_nonce, &aad_base, meta_ct_tag)?;
    let metadata: E2eeMetadataPlaintext = serde_json::from_slice(&plaintext)
        .map_err(|_| anyhow::anyhow!("invalid decrypted metadata JSON"))?;
    Ok((metadata, dek, eph_pub))
}

/// Decrypts an ephemeral encrypted JPEG blob and checks its SHA-256 integrity digest.
pub fn open_push_blob(
    raw_encrypted_blob: &[u8],
    descriptor: &E2eeBlobDescriptor,
    dek: &[u8; DEK_BYTES],
    eph_pub: &[u8; X25519_KEY_BYTES],
    context: PushAadContext,
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        raw_encrypted_blob.len() > NONCE_BYTES + TAG_BYTES
            && raw_encrypted_blob.len() <= MAX_ENCRYPTED_BLOB_RAW_BYTES,
        "encrypted blob size out of bounds"
    );
    let actual_sha = sha256_hex(raw_encrypted_blob);
    anyhow::ensure!(
        actual_sha == descriptor.sha256,
        "encrypted blob SHA-256 mismatch"
    );
    let nonce: [u8; NONCE_BYTES] = raw_encrypted_blob[..NONCE_BYTES]
        .try_into()
        .expect("12-byte blob nonce");
    let aad_base = build_aad_base(context);
    let blob_aad = build_blob_aad(&aad_base, &descriptor.id);
    let blob_key = hkdf_derive::<DEK_BYTES>(eph_pub, dek, BLOB_INFO)?;
    aes_gcm_open(
        &blob_key,
        nonce,
        &blob_aad,
        &raw_encrypted_blob[NONCE_BYTES..],
    )
}

/// Resizes and encodes an image file into a JPEG thumbnail fitting within 48 KiB.
pub fn encode_bounded_jpeg_thumbnail(path: &Path) -> anyhow::Result<Vec<u8>> {
    use std::io::Read as _;

    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_SOURCE_IMAGE_BYTES,
        "source image exceeds size limit"
    );
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_SOURCE_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let decoded = reader.decode()?;
    let (src_w, src_h) = (decoded.width(), decoded.height());
    for (max_dim, qualities) in [(480_u32, &[75_u8, 60, 45][..]), (320, &[55][..])] {
        let rgb = if src_w <= max_dim && src_h <= max_dim {
            decoded.to_rgb8()
        } else {
            decoded
                .resize(max_dim, max_dim, imageops::FilterType::Triangle)
                .to_rgb8()
        };
        for &quality in qualities {
            let mut out = Vec::new();
            JpegEncoder::new_with_quality(&mut out, quality).encode_image(&rgb)?;
            if out.len() <= MAX_SNAPSHOT_JPEG_BYTES {
                return Ok(out);
            }
        }
    }
    anyhow::bail!("unable to compress snapshot JPEG within {MAX_SNAPSHOT_JPEG_BYTES} bytes")
}

/// Generates a tiny valid synthetic JPEG thumbnail for `POST /cloud-notifications/test`.
pub fn generate_synthetic_test_jpeg() -> anyhow::Result<Vec<u8>> {
    let mut img = RgbImage::new(160, 90);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let r = u8::try_from((x * 255) / 160).unwrap_or(0);
        let g = u8::try_from((y * 255) / 90).unwrap_or(0);
        *pixel = Rgb([r, g, 140]);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 75).encode_image(&img)?;
    anyhow::ensure!(
        out.len() <= MAX_SNAPSHOT_JPEG_BYTES && out.starts_with(&[0xFF, 0xD8, 0xFF]),
        "synthetic test JPEG invalid"
    );
    Ok(out)
}

/// Returns the first 8 bytes of `SHA-256(public_key)`.
pub fn derive_key_id(public_key: &[u8; X25519_KEY_BYTES]) -> [u8; KEY_ID_BYTES] {
    let mut hasher = Context::new(&SHA256);
    hasher.update(public_key);
    let digest = hasher.finish();
    digest.as_ref()[..KEY_ID_BYTES]
        .try_into()
        .expect("SHA-256 digest must contain at least 8 bytes")
}

/// Encodes arbitrary bytes as URL-safe base64 without padding.
pub fn encode_b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes a fixed-length URL-safe base64 no-pad value.
pub fn decode_fixed_b64url<const N: usize>(encoded: &str, label: &str) -> anyhow::Result<[u8; N]> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|_| anyhow::anyhow!("{label} is not valid base64url"))?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("{label} must decode to exactly {N} bytes"))
}

/// Encodes bytes as lowercase hexadecimal.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Context::new(&SHA256);
    hasher.update(bytes);
    encode_hex(hasher.finish().as_ref())
}

fn build_aad_base(context: PushAadContext) -> Vec<u8> {
    let nvr_str = Uuid::from_bytes(context.nvr_id).hyphenated().to_string();
    let event_str = Uuid::from_bytes(context.cloud_event_id)
        .hyphenated()
        .to_string();
    let mut aad = Vec::with_capacity(104);
    aad.extend_from_slice(AAD_DOMAIN);
    aad.extend_from_slice(nvr_str.as_bytes());
    aad.push(0);
    aad.extend_from_slice(event_str.as_bytes());
    aad.push(0);
    aad.extend_from_slice(&context.issued_at.to_be_bytes());
    assert_eq!(aad.len(), 104);
    aad
}

fn build_blob_aad(aad_base: &[u8], blob_id_hex: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(aad_base.len() + 1 + blob_id_hex.len());
    aad.extend_from_slice(aad_base);
    aad.push(0);
    aad.extend_from_slice(blob_id_hex.as_bytes());
    aad
}

fn seal_optional_jpeg(
    eph_pub: &[u8; X25519_KEY_BYTES],
    randomness: &SealRandomness,
    aad_base: &[u8],
    raw_jpeg: &[u8],
) -> anyhow::Result<(E2eeBlobDescriptor, SealedPushBlob)> {
    anyhow::ensure!(
        !raw_jpeg.is_empty() && raw_jpeg.len() <= MAX_SNAPSHOT_JPEG_BYTES,
        "JPEG snapshot size out of bounds"
    );
    let blob_id = encode_hex(&randomness.blob_id);
    let fetch_token = Zeroizing::new(encode_b64url(randomness.fetch_token.as_slice()));
    let token_sha256_hex = sha256_hex(fetch_token.as_bytes());
    let blob_aad = build_blob_aad(aad_base, &blob_id);
    let blob_key = hkdf_derive::<DEK_BYTES>(eph_pub, randomness.dek.as_slice(), BLOB_INFO)?;
    let ct_tag = aes_gcm_seal(&blob_key, randomness.blob_nonce, &blob_aad, raw_jpeg)?;
    let mut raw_blob = Vec::with_capacity(NONCE_BYTES + ct_tag.len());
    raw_blob.extend_from_slice(&randomness.blob_nonce);
    raw_blob.extend_from_slice(&ct_tag);
    let blob_sha256 = sha256_hex(&raw_blob);
    Ok((
        E2eeBlobDescriptor {
            id: blob_id.clone(),
            token: fetch_token.as_str().to_owned(),
            sha256: blob_sha256,
            mime: "image/jpeg".to_owned(),
        },
        SealedPushBlob {
            blob_id,
            token_sha256_hex,
            encrypted_blob_b64url: encode_b64url(&raw_blob),
        },
    ))
}

fn encode_padded_metadata(metadata: &E2eeMetadataPlaintext) -> anyhow::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(metadata)?;
    anyhow::ensure!(
        bytes.len() <= META_MAX_PADDED_BYTES,
        "E2EE metadata exceeds {META_MAX_PADDED_BYTES} bytes"
    );
    let target = bytes
        .len()
        .max(META_MIN_PADDED_BYTES)
        .div_ceil(META_PAD_UNIT)
        * META_PAD_UNIT;
    anyhow::ensure!(
        target <= META_MAX_PADDED_BYTES,
        "padded E2EE metadata exceeds {META_MAX_PADDED_BYTES} bytes"
    );
    bytes.resize(target, b' ');
    Ok(bytes)
}

fn wrap_dek_for_recipient(
    nvr_key: &NvrE2eePrivateKey,
    eph_priv_bytes: &[u8; X25519_KEY_BYTES],
    eph_pub: &[u8; X25519_KEY_BYTES],
    recipient: &E2eeRecipient,
    aad_base: &[u8],
    dek: &[u8; DEK_BYTES],
) -> anyhow::Result<Vec<u8>> {
    let dh_eph = x25519_dh(eph_priv_bytes, &recipient.public_key)?;
    let nvr_priv = nvr_key.as_private_key()?;
    let dh_static = x25519_dh_key(&nvr_priv, &recipient.public_key)?;
    let mut ikm = Zeroizing::new([0_u8; 64]);
    ikm[..32].copy_from_slice(dh_eph.as_ref());
    ikm[32..].copy_from_slice(dh_static.as_ref());
    let mut salt = [0_u8; 96];
    salt[..32].copy_from_slice(eph_pub);
    salt[32..64].copy_from_slice(nvr_key.public_key_bytes());
    salt[64..96].copy_from_slice(&recipient.public_key);
    let mut info = [0_u8; 34];
    info[..WRAP_INFO_PREFIX.len()].copy_from_slice(WRAP_INFO_PREFIX);
    info[WRAP_INFO_PREFIX.len()..].copy_from_slice(&recipient.key_id);
    let okm = hkdf_derive::<44>(&salt, ikm.as_ref(), &info)?;
    let kek: [u8; 32] = okm[..32].try_into().expect("32-byte KEK");
    let nonce: [u8; 12] = okm[32..44].try_into().expect("12-byte wrap nonce");
    let mut wrap_aad = Vec::with_capacity(aad_base.len() + KEY_ID_BYTES);
    wrap_aad.extend_from_slice(aad_base);
    wrap_aad.extend_from_slice(&recipient.key_id);
    aes_gcm_seal(&kek, nonce, &wrap_aad, dek)
}

fn unwrap_dek(
    app_priv_bytes: &[u8; X25519_KEY_BYTES],
    app_pub: &[u8; X25519_KEY_BYTES],
    nvr_pub: &[u8; X25519_KEY_BYTES],
    eph_pub: &[u8; X25519_KEY_BYTES],
    key_id: &[u8; KEY_ID_BYTES],
    aad_base: &[u8],
    wrapped_dek: &[u8],
) -> anyhow::Result<[u8; DEK_BYTES]> {
    let dh_eph = x25519_dh(app_priv_bytes, eph_pub)?;
    let dh_static = x25519_dh(app_priv_bytes, nvr_pub)?;
    let mut ikm = Zeroizing::new([0_u8; 64]);
    ikm[..32].copy_from_slice(dh_eph.as_ref());
    ikm[32..].copy_from_slice(dh_static.as_ref());
    let mut salt = [0_u8; 96];
    salt[..32].copy_from_slice(eph_pub);
    salt[32..64].copy_from_slice(nvr_pub);
    salt[64..96].copy_from_slice(app_pub);
    let mut info = [0_u8; 34];
    info[..WRAP_INFO_PREFIX.len()].copy_from_slice(WRAP_INFO_PREFIX);
    info[WRAP_INFO_PREFIX.len()..].copy_from_slice(key_id);
    let okm = hkdf_derive::<44>(&salt, ikm.as_ref(), &info)?;
    let kek: [u8; 32] = okm[..32].try_into().expect("32-byte KEK");
    let nonce: [u8; 12] = okm[32..44].try_into().expect("12-byte wrap nonce");
    let mut wrap_aad = Vec::with_capacity(aad_base.len() + KEY_ID_BYTES);
    wrap_aad.extend_from_slice(aad_base);
    wrap_aad.extend_from_slice(key_id);
    let dek_vec = aes_gcm_open(&kek, nonce, &wrap_aad, wrapped_dek)?;
    dek_vec
        .try_into()
        .map_err(|_| anyhow::anyhow!("decrypted DEK has invalid length"))
}

fn x25519_dh(
    priv_bytes: &[u8; X25519_KEY_BYTES],
    peer_pub: &[u8; X25519_KEY_BYTES],
) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    let priv_key = PrivateKey::from_private_key(&X25519, priv_bytes)
        .map_err(|_| anyhow::anyhow!("invalid X25519 private key"))?;
    x25519_dh_key(&priv_key, peer_pub)
}

fn x25519_dh_key(
    priv_key: &PrivateKey,
    peer_pub: &[u8; X25519_KEY_BYTES],
) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    let peer = UnparsedPublicKey::new(&X25519, peer_pub);
    agree(
        priv_key,
        peer,
        anyhow::anyhow!("X25519 agreement failed"),
        |shared| {
            let mut out = Zeroizing::new([0_u8; 32]);
            out.copy_from_slice(shared);
            Ok(out)
        },
    )
}

fn hkdf_derive<const N: usize>(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
) -> anyhow::Result<Zeroizing<[u8; N]>> {
    let prk = Salt::new(HKDF_SHA256, salt).extract(ikm);
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, FixedOkmLen(N))
        .map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;
    let mut out = Zeroizing::new([0_u8; N]);
    okm.fill(out.as_mut_slice())
        .map_err(|_| anyhow::anyhow!("HKDF fill failed"))?;
    Ok(out)
}

fn aes_gcm_seal(
    key_bytes: &[u8; 32],
    nonce_bytes: [u8; NONCE_BYTES],
    aad: &[u8],
    plaintext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| anyhow::anyhow!("invalid AES-256-GCM key"))?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(aad),
        &mut in_out,
    )
    .map_err(|_| anyhow::anyhow!("AES-256-GCM seal failed"))?;
    Ok(in_out)
}

fn aes_gcm_open(
    key_bytes: &[u8; 32],
    nonce_bytes: [u8; NONCE_BYTES],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| anyhow::anyhow!("invalid AES-256-GCM key"))?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = Zeroizing::new(ciphertext_and_tag.to_vec());
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad),
            &mut in_out,
        )
        .map_err(|_| anyhow::anyhow!("AES-256-GCM authentication failed"))?;
    Ok(plaintext.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden_context() -> PushAadContext {
        PushAadContext {
            nvr_id: *Uuid::parse_str("01020304-0506-0708-090a-0b0c0d0e0f10")
                .expect("nvr uuid")
                .as_bytes(),
            cloud_event_id: *Uuid::parse_str("11223344-5566-7788-99aa-bbccddeeff00")
                .expect("evt uuid")
                .as_bytes(),
            issued_at: 1_765_678_900,
        }
    }

    #[test]
    fn golden_vector_round_trip_and_determinism() {
        let nvr_key = NvrE2eePrivateKey::from_raw_bytes([0x11; 32]).expect("nvr key");
        let app_priv_bytes = [0x22; 32];
        let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv_bytes).expect("app key");
        let recipient =
            E2eeRecipient::from_public_key_b64url(&app_key.public_key_b64url()).expect("recipient");
        let randomness = SealRandomness {
            eph_priv: Zeroizing::new([0x33; 32]),
            dek: Zeroizing::new([0x44; 32]),
            meta_nonce: [0x55; 12],
            blob_nonce: [0x66; 12],
            blob_id: [
                0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
                0x88, 0x99,
            ],
            fetch_token: Zeroizing::new([0x77; 32]),
        };
        let meta = E2eeMetadataPlaintext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("Person detected".to_owned()),
            score: Some(0.94),
            occurred_at: 1_765_678_900,
            event_id: Some("evt_123".to_owned()),
            blob: None,
        };
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0xFF, 0xD9,
        ];
        let sealed = seal_push_payload_with_randomness(
            &nvr_key,
            std::slice::from_ref(&recipient),
            golden_context(),
            &meta,
            Some(&jpeg),
            &randomness,
        )
        .expect("seal golden");
        let sealed_again = seal_push_payload_with_randomness(
            &nvr_key,
            std::slice::from_ref(&recipient),
            golden_context(),
            &meta,
            Some(&jpeg),
            &randomness,
        )
        .expect("seal golden repeat");
        assert_eq!(sealed, sealed_again);

        let blob = sealed.blob.as_ref().expect("blob");
        assert_eq!(
            nvr_key.public_key_b64url(),
            "e06Qm75__kTEZaIgA31gjuNYl9Me-XLwf3SJLLD3PxM"
        );
        assert_eq!(
            app_key.public_key_b64url(),
            "D6poTtKIZ7l_Smot7l34zpdOdrcBjj8iocTPJnhXDyA"
        );
        assert_eq!(
            sealed.enc_b64url,
            "AgB7DUfZNCf4MRFgeBx8cz_Yn4iXCu9JDYqg7hmky4obFAFlz1ybHeXUHwGYGlx_lR_nIvZy66uVoloOkNwEYA64YGBDbuky5Eq4aVzuFv77d8lzYLgwqq4gFVVVVVVVVVVVVVVVVY36d_Lx4I8SF4aWYtf8n7yN0Nf8SqqEJAhN0eGh0iNTpfBnSaPjNeQjJk1R-Xh7WitpT2Q48OT6fNUwSCRY6tigggCobWV_iMuIFkVPpz3At8TUyYJTIM1iy-1BIkccmhbRtTsS0aK8P4FMmyGlufMlcFxliosLAgstDlp9hn9Xhf6epIytvmD--ClR7sl-LsJLvtuAk-KedfJbVo_LQRVsczQ3Qx6uIi9q6sYO3RPVH2qBE4737NJRyUAjLRETtZcWqOg6T6lQH0afzD0E21PlPdRTwSbKK5KVPiJvK8CdTAIfcaeIhDRCASau8kU97ngJ4swK1gW4ICGt2GoW2CSL-bBgEjKBZiauptgMxxrk9SPjAMYQmjgJGYUa66BXGoD0xfu-cqpZoGwNl5dywWvTp02sq7V9u4msYIPPd_n9XrSxXHor6EbClEJY4Z59-_MCbhcMvByWIJmFm1NpAZG8KXnb21YQJMf4W7U8JkWXuSAqJK0PR3YO3aFabXYl95b-ozZCZWmXnft4jNZlt48"
        );
        assert_eq!(
            blob.encrypted_blob_b64url,
            "ZmZmZmZmZmZmZmZmSGz80kBizZ2Q_eEpp9kw4RP5O4R13BcVJFnmBg"
        );
        assert_eq!(
            blob.token_sha256_hex,
            "744e56ce4942481ce9f4e086f96c4203776da0165edd81ef34b7126c75a2fa77"
        );

        let key_debug = format!("{nvr_key:?}");
        assert!(!key_debug.contains(nvr_key.to_b64url().as_str()));
        let blob_debug = format!("{blob:?}");
        assert!(!blob_debug.contains(&blob.token_sha256_hex));
        assert!(!blob_debug.contains(&blob.encrypted_blob_b64url));

        let (opened_meta, dek, eph_pub) = open_push_payload(
            &sealed.enc_b64url,
            &app_priv_bytes,
            nvr_key.public_key_bytes(),
            golden_context(),
        )
        .expect("open golden");
        assert_eq!(opened_meta.camera_name.as_deref(), Some("Front Door"));
        assert_eq!(opened_meta.label.as_deref(), Some("Person detected"));
        assert_eq!(opened_meta.score, Some(0.94));
        let desc = opened_meta.blob.as_ref().expect("blob descriptor");
        let raw_blob = URL_SAFE_NO_PAD
            .decode(blob.encrypted_blob_b64url.as_bytes())
            .expect("decode blob");
        let decrypted_jpeg =
            open_push_blob(&raw_blob, desc, &dek, &eph_pub, golden_context()).expect("open blob");
        assert_eq!(decrypted_jpeg.as_slice(), jpeg.as_slice());

        // Wrong NVR public key or wrong event context must fail authentication.
        let wrong_nvr = NvrE2eePrivateKey::from_raw_bytes([0x99; 32]).expect("wrong nvr");
        assert!(
            open_push_payload(
                &sealed.enc_b64url,
                &app_priv_bytes,
                wrong_nvr.public_key_bytes(),
                golden_context()
            )
            .is_err()
        );
        let mut wrong_ctx = golden_context();
        wrong_ctx.issued_at += 1;
        assert!(
            open_push_payload(
                &sealed.enc_b64url,
                &app_priv_bytes,
                nvr_key.public_key_bytes(),
                wrong_ctx
            )
            .is_err()
        );
    }

    #[test]
    fn synthetic_test_jpeg_is_valid_and_bounded() {
        let jpeg = generate_synthetic_test_jpeg().expect("synthetic jpeg");
        assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
        assert!(jpeg.len() <= MAX_SNAPSHOT_JPEG_BYTES);
    }

    #[test]
    fn snapshot_only_metadata_round_trips_without_camera_or_label() {
        let nvr_key = NvrE2eePrivateKey::from_raw_bytes([0x12; 32]).expect("nvr key");
        let app_priv = [0x23; 32];
        let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv).expect("app key");
        let recipient =
            E2eeRecipient::from_public_key_b64url(&app_key.public_key_b64url()).expect("recipient");
        let meta = E2eeMetadataPlaintext {
            camera_name: None,
            label: None,
            score: None,
            occurred_at: 1_765_678_901,
            event_id: None,
            blob: None,
        };
        let jpeg = generate_synthetic_test_jpeg().expect("synthetic jpeg");
        let sealed = seal_push_payload(
            &nvr_key,
            std::slice::from_ref(&recipient),
            golden_context(),
            &meta,
            Some(&jpeg),
        )
        .expect("seal snapshot only");
        let (opened, dek, eph_pub) = open_push_payload(
            &sealed.enc_b64url,
            &app_priv,
            nvr_key.public_key_bytes(),
            golden_context(),
        )
        .expect("open snapshot only");
        assert!(opened.camera_name.is_none());
        assert!(opened.label.is_none());
        let desc = opened.blob.as_ref().expect("blob descriptor");
        let blob = sealed.blob.as_ref().expect("sealed blob");
        let raw_blob = URL_SAFE_NO_PAD
            .decode(blob.encrypted_blob_b64url.as_bytes())
            .expect("decode blob");
        let decrypted =
            open_push_blob(&raw_blob, desc, &dek, &eph_pub, golden_context()).expect("open blob");
        assert_eq!(decrypted, jpeg);
    }

    #[test]
    fn rejects_low_order_keys_bad_flags_and_oversized_envelopes() {
        let low_order = encode_b64url(&[0_u8; X25519_KEY_BYTES]);
        assert!(E2eeRecipient::from_public_key_b64url(&low_order).is_err());

        let nvr_key = NvrE2eePrivateKey::from_raw_bytes([0x13; 32]).expect("nvr key");
        let app_priv = [0x24; 32];
        let oversized = "A".repeat(MAX_ENVELOPE_B64_BYTES + 1);
        assert!(
            open_push_payload(
                &oversized,
                &app_priv,
                nvr_key.public_key_bytes(),
                golden_context()
            )
            .is_err()
        );

        let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv).expect("app key");
        let recipient =
            E2eeRecipient::from_public_key_b64url(&app_key.public_key_b64url()).expect("recipient");
        let meta = E2eeMetadataPlaintext {
            camera_name: Some("Gate".to_owned()),
            label: Some("Motion".to_owned()),
            score: None,
            occurred_at: 1_765_678_900,
            event_id: None,
            blob: None,
        };
        let sealed = seal_push_payload(
            &nvr_key,
            std::slice::from_ref(&recipient),
            golden_context(),
            &meta,
            None,
        )
        .expect("seal");
        let mut raw = URL_SAFE_NO_PAD
            .decode(sealed.enc_b64url.as_bytes())
            .expect("decode");
        raw[1] = 0x01;
        let mutated = encode_b64url(&raw);
        assert!(
            open_push_payload(
                &mutated,
                &app_priv,
                nvr_key.public_key_bytes(),
                golden_context()
            )
            .is_err()
        );
    }

    #[test]
    fn encodes_bounded_jpeg_thumbnail_from_file() {
        let dir = std::env::temp_dir().join(format!("keeppeek-e2ee-thumb-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("tiny.jpg");
        let img = RgbImage::new(120, 80);
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&img)
            .expect("encode");
        std::fs::write(&path, out).expect("write");
        let thumb = encode_bounded_jpeg_thumbnail(&path).expect("thumb");
        assert!(thumb.starts_with(&[0xFF, 0xD8, 0xFF]));
        assert!(thumb.len() <= MAX_SNAPSHOT_JPEG_BYTES);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
