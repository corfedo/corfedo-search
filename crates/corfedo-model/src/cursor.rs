//! Bounded binary continuations; authorization and build agreement are checked by each operation.
use crate::{BuildPin, ReadScope};
use sha2::{Digest, Sha256};
pub const MAX_CURSOR_BYTES: usize = 4096;
const VERSION: u8 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContinuationError {
    #[error("invalid or mismatched continuation")]
    Invalid,
    #[error("continuation scope changed")]
    ScopeChanged,
    #[error("continuation snapshot is stale")]
    StaleSnapshot,
}

/// Streams domain-separated primitive values without a scope-sized intermediate buffer.
pub struct DigestWriter(Sha256);
impl DigestWriter {
    pub fn bytes(&mut self, value: &[u8]) {
        self.0.update(value);
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes(&[value]);
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn string(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.bytes(value.as_bytes());
    }

    pub fn scope(&mut self, scope: &ReadScope) {
        self.bytes(scope.tenant_id().as_uuid().as_bytes());
        self.u64(scope.repositories().len() as u64);
        for repo in scope.repositories() {
            self.u64(repo.get());
        }
    }

    pub fn build(&mut self, pin: &BuildPin) {
        self.u64(pin.repository_id.get());
        self.bytes(pin.build.build_id.as_uuid().as_bytes());
        self.u32(pin.build.attempt.get());
    }
}

pub fn digest(domain: &str, write: impl FnOnce(&mut DigestWriter)) -> [u8; 32] {
    let mut writer = DigestWriter(Sha256::new());
    writer.string(domain);
    write(&mut writer);
    writer.0.finalize().into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorPosition {
    Symbols(u32),
    /// The last entry returned, in listing order: directories before files, each by path.
    Tree {
        directory: bool,
        path: String,
    },
}

impl CursorPosition {
    pub fn operation(&self) -> u8 {
        match self {
            Self::Symbols(_) => 1,
            Self::Tree { .. } => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadCursor {
    pub intent: [u8; 32],
    pub scope: [u8; 32],
    pub snapshot: [u8; 32],
    pub position: CursorPosition,
}

pub fn encode_cursor(value: &ReadCursor) -> Result<Vec<u8>, ContinuationError> {
    let mut out = vec![VERSION, value.position.operation()];
    out.extend(value.intent);
    out.extend(value.scope);
    out.extend(value.snapshot);
    match &value.position {
        CursorPosition::Symbols(last) => out.extend(last.to_le_bytes()),
        CursorPosition::Tree { directory, path } => {
            out.push(u8::from(*directory));
            write_string(&mut out, path)?
        }
    }
    if out.len() > MAX_CURSOR_BYTES {
        return Err(ContinuationError::Invalid);
    }
    Ok(out)
}

fn write_string(out: &mut Vec<u8>, value: &str) -> Result<(), ContinuationError> {
    let len = u16::try_from(value.len()).map_err(|_| ContinuationError::Invalid)?;
    if out.len() + 2 + value.len() > MAX_CURSOR_BYTES {
        return Err(ContinuationError::Invalid);
    }
    out.extend(len.to_le_bytes());
    out.extend(value.as_bytes());
    Ok(())
}

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], ContinuationError> {
        let bytes = self.0.get(..N).ok_or(ContinuationError::Invalid)?;
        let value = bytes.try_into().map_err(|_| ContinuationError::Invalid)?;
        self.0 = &self.0[N..];
        Ok(value)
    }

    fn string(&mut self) -> Result<String, ContinuationError> {
        let len = u16::from_le_bytes(self.fixed()?) as usize;
        let value = std::str::from_utf8(self.0.get(..len).ok_or(ContinuationError::Invalid)?)
            .map_err(|_| ContinuationError::Invalid)?
            .to_owned();
        self.0 = &self.0[len..];
        Ok(value)
    }
}

pub fn decode_cursor(bytes: &[u8]) -> Result<ReadCursor, ContinuationError> {
    if bytes.len() > MAX_CURSOR_BYTES {
        return Err(ContinuationError::Invalid);
    }
    let mut reader = Reader(bytes);
    let [version, operation] = reader.fixed()?;
    if version != VERSION {
        return Err(ContinuationError::Invalid);
    }
    let intent = reader.fixed()?;
    let scope = reader.fixed()?;
    let snapshot = reader.fixed()?;
    let position = match operation {
        1 => CursorPosition::Symbols(u32::from_le_bytes(reader.fixed()?)),
        2 => {
            let [directory] = reader.fixed()?;
            if directory > 1 {
                return Err(ContinuationError::Invalid);
            }
            CursorPosition::Tree {
                directory: directory == 1,
                path: reader.string()?,
            }
        }
        _ => return Err(ContinuationError::Invalid),
    };
    if !reader.0.is_empty() {
        return Err(ContinuationError::Invalid);
    }
    Ok(ReadCursor {
        intent,
        scope,
        snapshot,
        position,
    })
}
