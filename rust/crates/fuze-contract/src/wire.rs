//! Private parent/worker pipe. Raw title pixels only; never base64 or encoded screenshots.
use crate::{titles::Atlas, CardSlots, Layout, Slot};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
pub const MAX_PIXELS: usize = 4096 * 256 * 4;
pub const MAX_REPLY: usize = 8192;
pub const ICON_SLOT_BYTES: usize = 64 * 64 * 3;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid-worker-protocol")
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub generation: u64,
    pub sequence: u64,
}
pub struct Request {
    pub id: Identity,
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    pub pixels: Vec<u8>,
    pub icons: Option<Vec<u8>>,
}
impl Request {
    pub fn from_atlas(id: Identity, atlas: &Atlas<'_>) -> Self {
        Self::from_atlas_with_icons(id, atlas, None)
    }
    pub fn from_atlas_with_icons(id: Identity, atlas: &Atlas<'_>, icons: Option<Vec<u8>>) -> Self {
        Self {
            id,
            width: atlas.title_width,
            height: atlas.title_height,
            layout: atlas.layout,
            pixels: atlas.bytes().to_vec(),
            icons,
        }
    }
    pub fn atlas(&self) -> io::Result<Atlas<'_>> {
        if self.id.generation == 0 || self.id.sequence == 0 {
            return Err(invalid());
        }
        if let Some(icons) = &self.icons {
            if icons.len() != self.layout.count() * ICON_SLOT_BYTES {
                return Err(invalid());
            }
        }
        Atlas::with_layout(&self.pixels, self.width, self.height, self.layout)
            .map_err(|_| invalid())
    }
    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        self.atlas()?;
        let magic = match (self.layout, self.icons.is_some()) {
            (Layout::Three, false) => b"FZA1",
            (Layout::Four, false) => b"FZA4",
            (Layout::Three, true) => b"FZI3",
            (Layout::Four, true) => b"FZI4",
        };
        out.write_all(magic)?;
        out.write_all(&self.id.generation.to_le_bytes())?;
        out.write_all(&self.id.sequence.to_le_bytes())?;
        out.write_all(&self.width.to_le_bytes())?;
        out.write_all(&self.height.to_le_bytes())?;
        out.write_all(&self.pixels)?;
        if let Some(icons) = &self.icons {
            out.write_all(icons)?;
        }
        out.flush()
    }
    pub fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        let mut header = [0u8; 28];
        // Clean EOF is shutdown. A partial header is a protocol error.
        loop {
            match input.read(&mut header[..1]) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        input.read_exact(&mut header[1..])?;
        let (layout, has_icons) = match &header[..4] {
            b"FZA1" => (Layout::Three, false),
            b"FZA4" => (Layout::Four, false),
            b"FZI3" => (Layout::Three, true),
            b"FZI4" => (Layout::Four, true),
            _ => return Err(invalid()),
        };
        let id = Identity {
            generation: u64::from_le_bytes(header[4..12].try_into().unwrap()),
            sequence: u64::from_le_bytes(header[12..20].try_into().unwrap()),
        };
        let width = u32::from_le_bytes(header[20..24].try_into().unwrap());
        let height = u32::from_le_bytes(header[24..28].try_into().unwrap());
        if id.generation == 0
            || id.sequence == 0
            || width == 0
            || width > 1365
            || width as usize * layout.count() > 4096
            || height == 0
            || height > 256
        {
            return Err(invalid());
        }
        let mut pixels = vec![0; width as usize * height as usize * layout.count() * 4];
        input.read_exact(&mut pixels)?;
        let icons = if has_icons {
            let mut buf = vec![0; layout.count() * ICON_SLOT_BYTES];
            input.read_exact(&mut buf)?;
            Some(buf)
        } else {
            None
        };
        Ok(Some(Self {
            id,
            width,
            height,
            layout,
            pixels,
            icons,
        }))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveBackend {
    Cpu,
    DirectMl,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Ready {
        schema: u16,
        backend: ActiveBackend,
        fallback_count: u8,
    },
    Result {
        id: Identity,
        slots: CardSlots<Slot>,
        #[serde(default)]
        title_kind: TitleKind,
        #[serde(default)]
        title_reads: CardSlots<TitleRead>,
        ocr_ms: f64,
        backend: ActiveBackend,
        fallback_count: u8,
    },
    Failed {
        id: Identity,
        #[serde(default)]
        cause: InferenceFailure,
    },
}
/// Fixed categories only; never transport native error strings or recognized text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InferenceFailure {
    #[default]
    Unknown,
    Input,
    Execution,
    OutputShape,
    OutputValue,
}
impl InferenceFailure {
    pub fn host_code(self) -> &'static str {
        match self {
            Self::Unknown => "worker-inference-failed",
            Self::Input => "worker-inference-input",
            Self::Execution => "worker-inference-execution",
            Self::OutputShape => "worker-inference-output-shape",
            Self::OutputValue => "worker-inference-output-value",
        }
    }
}
/// Evidence from the title regions; no full-screen or actual-claim assertion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleKind {
    #[default]
    Unknown,
    Candidate,
    StatShard,
    SkillChoice,
}
/// Fixed diagnostic categories; never contains OCR text or pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TitleRead {
    #[default]
    Unknown,
    Empty,
    LowConfidence,
    NoCatalog,
    Ambiguous,
    Exact,
    Alias,
    Fuzzy,
    StatShard,
}
pub fn write_reply(out: &mut impl Write, reply: &Reply) -> io::Result<()> {
    let bytes = serde_json::to_vec(reply).map_err(|_| invalid())?;
    if bytes.len() > MAX_REPLY {
        return Err(invalid());
    }
    out.write_all(&(bytes.len() as u32).to_le_bytes())?;
    out.write_all(&bytes)?;
    out.flush()
}
pub fn read_reply(input: &mut impl Read) -> io::Result<Reply> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_REPLY {
        return Err(invalid());
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_packets_roundtrip_and_reject_invalid_lengths() {
        for (layout, magic) in [(Layout::Three, b"FZI3"), (Layout::Four, b"FZI4")] {
            let pixels = vec![7u8; layout.count() * 4];
            let atlas = Atlas::with_layout(&pixels, 1, 1, layout).unwrap();
            let icons = vec![42u8; layout.count() * ICON_SLOT_BYTES];
            let request = Request::from_atlas_with_icons(
                Identity {
                    generation: 2,
                    sequence: 3,
                },
                &atlas,
                Some(icons.clone()),
            );
            let mut message = Vec::new();
            request.write(&mut message).unwrap();
            assert_eq!(&message[..4], magic);
            let returned = Request::read(&mut message.as_slice()).unwrap().unwrap();
            assert_eq!(returned.layout, layout);
            assert_eq!(returned.icons.as_deref(), Some(icons.as_slice()));
            let bad = Request::from_atlas_with_icons(
                Identity {
                    generation: 2,
                    sequence: 4,
                },
                &atlas,
                Some(vec![1u8; 16]),
            );
            assert!(bad.atlas().is_err());
            assert!(bad.write(&mut Vec::new()).is_err());
        }
    }
    #[test]
    fn fourth_title_crosses_the_worker_pipe_and_three_card_packets_keep_their_format() {
        for (layout, magic) in [(Layout::Three, b"FZA1"), (Layout::Four, b"FZA4")] {
            let mut pixels = vec![0; layout.count() * 4];
            pixels[layout.count() * 4 - 2] = 91;
            let atlas = Atlas::with_layout(&pixels, 1, 1, layout).unwrap();
            let request = Request::from_atlas(
                Identity {
                    generation: 1,
                    sequence: 1,
                },
                &atlas,
            );
            let mut message = Vec::new();
            request.write(&mut message).unwrap();
            assert_eq!(&message[..4], magic);
            let returned = Request::read(&mut message.as_slice()).unwrap().unwrap();
            assert_eq!(returned.layout, layout);
            assert_eq!(
                returned
                    .atlas()
                    .unwrap()
                    .rgb_slot(layout.count() - 1)
                    .unwrap(),
                [91, 0, 0],
            );
            assert!(Request::read(&mut &message[..message.len() - 1]).is_err());
        }
    }
    #[test]
    fn bounded_binary_transport_preserves_slots_and_rejects_truncation() {
        let bytes = [0u8; 24];
        let atlas = Atlas::new(&bytes, 2, 1).unwrap();
        let r = Request::from_atlas(
            Identity {
                generation: 1,
                sequence: 2,
            },
            &atlas,
        );
        let mut wire = vec![];
        r.write(&mut wire).unwrap();
        assert_eq!(
            Request::read(&mut &wire[..]).unwrap().unwrap().pixels,
            bytes
        );
        assert!(Request::read(&mut &wire[..wire.len() - 1]).is_err());
        wire[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Request::read(&mut &wire[..]).is_err());
        assert!(Request::read(&mut &[][..]).unwrap().is_none());
        assert!(read_reply(&mut &(u32::MAX.to_le_bytes())[..]).is_err());
    }
}

const MAX_CATALOG: usize = 2 * 1024 * 1024;
fn valid_catalog(catalog: &std::collections::HashMap<String, u32>) -> bool {
    !catalog.is_empty()
        && catalog.len() <= 10000
        && catalog.iter().all(|(name, id)| {
            *id > 0
                && !name.is_empty()
                && name.chars().count() <= 80
                && !name.chars().any(char::is_control)
        })
}
/// Serialized once at startup; retained across the one CPU fallback, never per frame.
pub fn encode_catalog(catalog: &std::collections::HashMap<String, u32>) -> io::Result<Vec<u8>> {
    if !valid_catalog(catalog) {
        return Err(invalid());
    }
    let bytes = serde_json::to_vec(catalog).map_err(|_| invalid())?;
    if bytes.len() > MAX_CATALOG {
        return Err(invalid());
    }
    Ok(bytes)
}
pub fn read_catalog(input: &mut impl Read) -> io::Result<std::collections::HashMap<String, u32>> {
    let mut size = [0u8; 4];
    input.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if size == 0 || size > MAX_CATALOG {
        return Err(invalid());
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    let catalog = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !valid_catalog(&catalog) {
        return Err(invalid());
    }
    Ok(catalog)
}

#[cfg(test)]
mod catalog_tests {
    use super::*;
    #[test]
    fn startup_catalog_roundtrip_rejects_oversize_and_truncation() {
        let catalog = std::collections::HashMap::from([("fixture".into(), 42)]);
        let bytes = encode_catalog(&catalog).unwrap();
        let mut packet = (bytes.len() as u32).to_le_bytes().to_vec();
        packet.extend(bytes);
        assert_eq!(read_catalog(&mut packet.as_slice()).unwrap(), catalog);
        assert!(read_catalog(&mut &packet[..packet.len() - 1]).is_err());
        assert!(read_catalog(&mut &((MAX_CATALOG + 1) as u32).to_le_bytes()[..]).is_err());
        assert!(encode_catalog(&std::collections::HashMap::from([("bad".into(), 0)])).is_err());
    }
}
