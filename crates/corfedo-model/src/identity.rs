use std::{
    fmt,
    num::{NonZeroU32, NonZeroU64},
    str::FromStr,
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid {0}")]
pub struct ModelError(pub &'static str);

macro_rules! numeric_id {
    ($name:ident, $ty:ty, $nonzero:ty) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($nonzero);
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                self.get().serialize(s)
            }
        }
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Self::new(<$ty>::deserialize(d)?).map_err(serde::de::Error::custom)
            }
        }
        impl $name {
            pub fn new(value: $ty) -> Result<Self, ModelError> {
                <$nonzero>::new(value)
                    .map(Self)
                    .ok_or(ModelError(stringify!($name)))
            }
            pub fn get(self) -> $ty {
                self.0.get()
            }
        }
    };
}
numeric_id!(RepositoryId, u64, NonZeroU64);
numeric_id!(BuildAttemptNumber, u32, NonZeroU32);
numeric_id!(AssignmentRevision, u64, NonZeroU64);
numeric_id!(PlacementSnapshotRevision, u64, NonZeroU64);
numeric_id!(ArtifactFormatVersion, u32, NonZeroU32);

pub fn uuid_from_bytes(bytes: &[u8]) -> Result<Uuid, ModelError> {
    let id = Uuid::from_slice(bytes).map_err(|_| ModelError("UUID bytes"))?;
    if id.is_nil() {
        return Err(ModelError("UUID bytes"));
    }
    Ok(id)
}

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Uuid);
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                self.to_string().serialize(s)
            }
        }
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                String::deserialize(d)?
                    .parse()
                    .map_err(serde::de::Error::custom)
            }
        }
        impl $name {
            pub fn as_uuid(self) -> Uuid {
                self.0
            }
        }
        impl TryFrom<Uuid> for $name {
            type Error = ModelError;
            fn try_from(id: Uuid) -> Result<Self, Self::Error> {
                if id.is_nil() {
                    return Err(ModelError(stringify!($name)));
                }
                Ok(Self(id))
            }
        }
        impl FromStr for $name {
            type Err = ModelError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                // A single canonical UUID spelling, rather than permissive UUID aliases.
                let id = Uuid::parse_str(value).map_err(|_| ModelError(stringify!($name)))?;
                if id.is_nil() || id.hyphenated().to_string() != value {
                    return Err(ModelError(stringify!($name)));
                }
                Ok(Self(id))
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}
uuid_id!(TenantId);
uuid_id!(BuildId);
uuid_id!(ArtifactId);
uuid_id!(NodeIncarnation);
uuid_id!(CompletionId);

/// A stable engine node ID: one SPIFFE ID path segment of 1 to 128 ASCII letters, digits, `.`, `-` and `_`,
/// neither `.` nor `..`, as the node's certificate names it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(String);
impl NodeId {
    pub fn new(value: String) -> Result<Self, ModelError> {
        if value.is_empty()
            || value.len() > 128
            || value == "."
            || value == ".."
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(ModelError("NodeId"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeIdentity {
    pub id: NodeId,
    pub incarnation: NodeIncarnation,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct BuildAttemptIdentity {
    pub build_id: BuildId,
    pub attempt: BuildAttemptNumber,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceRevision(String);
impl SourceRevision {
    pub fn new(value: String) -> Result<Self, ModelError> {
        if !matches!(value.len(), 40 | 64)
            || value.bytes().all(|b| b == b'0')
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ModelError("SourceRevision"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// File or directory path inside a repository, as Git stores it: UTF-8 text of 1 to 4096 bytes, `/`-separated
/// components that are not empty, `.` or `..`, and no control characters. Every other character, `:` and `\`
/// included, is part of the name; paths are compared byte for byte and never normalized. The platform applies the
/// same rule (`CodeReadPath`), and `proto/corfedo/engine/v1/content.proto` states it for the protocol.
/// Filesystem adapters must additionally defend against symlinks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepositoryPath(String);
impl RepositoryPath {
    pub fn new(value: String) -> Result<Self, ModelError> {
        Self::check(&value)?;
        Ok(Self(value))
    }

    /// Checks `value` by the rule of [`Self::new`] without taking it.
    pub fn check(value: &str) -> Result<(), ModelError> {
        if !path_components_valid(value) {
            return Err(ModelError("RepositoryPath"));
        }
        Ok(())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Requested bytes owned by the path string, excluding allocator overhead.
    pub fn heap_bytes(&self) -> usize {
        self.0.capacity()
    }
}

/// Object key relative to a configured storage root. It follows the repository path rule and also excludes `\` and `:`,
/// so a Windows path, drive letter or URL given as a key or key prefix is refused.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StorageKey(String);
impl StorageKey {
    pub fn new(value: String) -> Result<Self, ModelError> {
        if !path_components_valid(&value) || value.contains(['\\', ':']) {
            return Err(ModelError("StorageKey"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn path_components_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && !value.chars().any(char::is_control)
        && value
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "ByteRangeData")]
pub struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    pub fn new(start: u64, end: u64) -> Result<Self, ModelError> {
        if end < start {
            return Err(ModelError("ByteRange"));
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn end(self) -> u64 {
        self.end
    }
}

impl serde::Serialize for SourceRevision {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_str().serialize(s)
    }
}

impl<'de> serde::Deserialize<'de> for SourceRevision {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for RepositoryPath {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_str().serialize(s)
    }
}

impl<'de> serde::Deserialize<'de> for RepositoryPath {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for StorageKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.as_str().serialize(s)
    }
}

impl<'de> serde::Deserialize<'de> for StorageKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ByteRangeData {
    start: u64,
    end: u64,
}

impl TryFrom<ByteRangeData> for ByteRange {
    type Error = ModelError;
    fn try_from(v: ByteRangeData) -> Result<Self, Self::Error> {
        Self::new(v.start, v.end)
    }
}
