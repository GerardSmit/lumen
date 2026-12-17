//! Bit fields of an unsigned 32 bit word.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldError {
    NegativeField,
    NonPositiveWidth,
    OutOfRange,
}

impl FieldError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::NegativeField => "field cannot be negative",
            Self::NonPositiveWidth => "width must be positive",
            Self::OutOfRange => "trying to access non-existent bits",
        }
    }
}

/// Validate the position and width of a field.
pub fn field(position: i64, width: i64) -> Result<(u32, u32), FieldError> {
    if position < 0 {
        return Err(FieldError::NegativeField);
    }
    if width <= 0 {
        return Err(FieldError::NonPositiveWidth);
    }
    if position + width > 32 {
        return Err(FieldError::OutOfRange);
    }
    Ok((position as u32, width as u32))
}

pub const fn mask(width: u32) -> u32 {
    if width >= 32 { u32::MAX } else { (1u32 << width) - 1 }
}

pub const fn extract(n: u32, position: u32, width: u32) -> u32 {
    (n >> position) & mask(width)
}

pub const fn replace(n: u32, value: u32, position: u32, width: u32) -> u32 {
    let m = mask(width);
    (n & !(m << position)) | ((value & m) << position)
}

/// Shift left by a positive count and right by a negative one. Counts of the
/// word width or more give zero.
pub fn shift(x: u32, by: i32) -> u32 {
    if by < 0 { x.checked_shr(by.unsigned_abs()).unwrap_or(0) } else { x.checked_shl(by as u32).unwrap_or(0) }
}

/// Arithmetic shift right, negative counts shift left.
pub fn arithmetic_shift(x: u32, by: i32) -> u32 {
    if by < 0 || x & 0x8000_0000 == 0 {
        shift(x, by.wrapping_neg())
    } else if by >= 32 {
        u32::MAX
    } else {
        ((x as i32) >> by) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_and_shifts() {
        assert_eq!(field(30, 3), Err(FieldError::OutOfRange));
        assert_eq!(extract(0xF0, 4, 4), 0xF);
        assert_eq!(replace(0, 0x1F, 4, 4), 0xF0);
        assert_eq!(shift(1, 32), 0);
        assert_eq!(shift(0x80, -7), 1);
        assert_eq!(arithmetic_shift(0x8000_0000, 31), u32::MAX);
        assert_eq!(arithmetic_shift(0x8000_0000, 40), u32::MAX);
    }
}
