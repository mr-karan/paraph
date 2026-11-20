use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    MissingRootDoc,
    ExceedsMaxDepth { max_depth: usize },
    MissingNodeName,
    UnknownNodeName(String),
    InvalidContainerChild { parent: String, reason: String },
    InvalidHeadingLevel(i64),
    InvalidMarkKey(String),
    UnsafeLinkHref(String),
    UnsafeImageSrc(String),
    Loro(String),
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingRootDoc => write!(
                f,
                "root 'doc' LoroMap is uninitialized; call init_empty_doc first"
            ),
            Self::ExceedsMaxDepth { max_depth } => {
                write!(
                    f,
                    "document container tree exceeds max depth of {max_depth}"
                )
            }
            Self::MissingNodeName => write!(f, "LoroMap node is missing string 'nodeName'"),
            Self::UnknownNodeName(name) => {
                write!(f, "nodeName '{name}' is not permitted in the GFM schema")
            }
            Self::InvalidContainerChild { parent, reason } => {
                write!(f, "invalid child inside '{parent}': {reason}")
            }
            Self::InvalidHeadingLevel(level) => {
                write!(f, "heading level {level} is out of range 1..=6")
            }
            Self::InvalidMarkKey(key) => {
                write!(
                    f,
                    "text style mark key '{key}' is not permitted in the GFM schema"
                )
            }
            Self::UnsafeLinkHref(href) => {
                write!(f, "link href '{href}' uses a disallowed URL scheme")
            }
            Self::UnsafeImageSrc(src) => {
                write!(f, "image src '{src}' is missing or uses a disallowed URL")
            }
            Self::Loro(msg) => write!(f, "Loro error during schema check: {msg}"),
        }
    }
}

impl std::error::Error for SchemaError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestViolation {
    MalformedUpdate(String),
    DocTooLarge { size: usize, max: usize },
    Schema(SchemaError),
    UnauthorizedDeletion(String),
    UnmarkedInsertion(String),
    SpoofedAttribution(String),
    UnauthorizedMarkChange(String),
    UnauthorizedBlockMutation(String),
    InvalidNestedParent(String),
    PermissionDenied(String),
}

impl fmt::Display for SuggestViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedUpdate(msg) => write!(f, "malformed CRDT update: {msg}"),
            Self::DocTooLarge { size, max } => {
                write!(f, "document size {size} bytes exceeds max {max} bytes")
            }
            Self::Schema(err) => write!(f, "schema violation: {err}"),
            Self::UnauthorizedDeletion(msg) => write!(f, "unauthorized deletion: {msg}"),
            Self::UnmarkedInsertion(msg) => write!(f, "unmarked insertion: {msg}"),
            Self::SpoofedAttribution(msg) => write!(f, "spoofed attribution: {msg}"),
            Self::UnauthorizedMarkChange(msg) => write!(f, "unauthorized mark change: {msg}"),
            Self::UnauthorizedBlockMutation(msg) => {
                write!(f, "unauthorized block mutation: {msg}")
            }
            Self::InvalidNestedParent(msg) => write!(f, "invalid nested parent: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
        }
    }
}

impl std::error::Error for SuggestViolation {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(err) => Some(err),
            _ => None,
        }
    }
}

impl From<SchemaError> for SuggestViolation {
    fn from(value: SchemaError) -> Self {
        Self::Schema(value)
    }
}

#[derive(Debug)]
pub enum CoreError {
    Schema(SchemaError),
    Loro(loro::LoroError),
    Encode(loro::LoroEncodeError),
    Json(serde_json::Error),
    InvalidInput(String),
    PermissionDenied(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Schema(err) => write!(f, "schema validation failed: {err}"),
            Self::Loro(err) => write!(f, "Loro operation failed: {err}"),
            Self::Encode(err) => write!(f, "Loro encoding failed: {err}"),
            Self::Json(err) => write!(f, "JSON serialization failed: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "permission denied: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(err) => Some(err),
            Self::Loro(err) => Some(err),
            Self::Encode(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::InvalidInput(_) | Self::PermissionDenied(_) => None,
        }
    }
}

impl From<SchemaError> for CoreError {
    fn from(value: SchemaError) -> Self {
        Self::Schema(value)
    }
}

impl From<loro::LoroError> for CoreError {
    fn from(value: loro::LoroError) -> Self {
        Self::Loro(value)
    }
}

impl From<loro::LoroEncodeError> for CoreError {
    fn from(value: loro::LoroEncodeError) -> Self {
        Self::Encode(value)
    }
}

impl From<serde_json::Error> for CoreError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}
