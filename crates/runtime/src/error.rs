use std::fmt;

#[derive(Debug, PartialEq)]
pub enum Error {
    UnexpectedEof,
    VarIntOverflow,
    InvalidEnumVariant,
    UnsupportedVersion(u64),
    InvalidLength,
    ConstraintViolation { field: &'static str, min: Option<f64>, max: Option<f64> },
    InvalidInternIndex,
    DiscriminantOverflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of buffer"),
            Self::VarIntOverflow => f.write_str("varint overflowed u64"),
            Self::InvalidEnumVariant => f.write_str("invalid enum variant"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported message version: {v}"),
            Self::InvalidLength => f.write_str("declared length exceeds buffer"),
            Self::ConstraintViolation { field, min, max } => {
                write!(f, "field `{field}` violated its constraint (min: {min:?}, max: {max:?})")
            }
            Self::InvalidInternIndex => f.write_str("string-interning table index out of range"),
            Self::DiscriminantOverflow => f.write_str("union discriminant doesn't fit this wire version's width"),
        }
    }
}

impl std::error::Error for Error {}

pub type PojocResult<T> = Result<T, Error>;
