use super::{impl_packet_for, impl_request_id, Packet, RequestId};

/// Implementation for `SSH_FXP_HANDLE`
#[derive(Debug, Serialize, Deserialize)]
pub struct Handle {
    pub id: u32,
    #[serde(with = "opaque")]
    pub handle: String,
}

/// A handle is opaque bytes, not text. OpenSSH's is a 4-byte counter, so the 129th handle open
/// at once is `00 00 00 80`, which is not UTF-8: read as text like the other strings, each byte
/// from 0x80 up became U+FFFD, and what went back to the server was no handle of its own (it
/// answers `Failure`). The handle stays a `String`, but holds one `char` per byte (U+0000 to
/// U+00FF) and goes back out as those same bytes. A server built on this crate has to keep the
/// handles it makes up within those chars.
pub(crate) mod opaque {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(handle: &str, serializer: S) -> Result<S::Ok, S::Error> {
        match handle.chars().map(u8::try_from).collect::<Result<Vec<u8>, _>>() {
            Ok(bytes) => serializer.serialize_bytes(&bytes),
            Err(_) => serializer.serialize_str(handle),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        let bytes = serde_bytes::ByteBuf::deserialize(deserializer)?;
        Ok(bytes.iter().map(|&byte| char::from(byte)).collect())
    }
}

impl_request_id!(Handle);
impl_packet_for!(Handle);
