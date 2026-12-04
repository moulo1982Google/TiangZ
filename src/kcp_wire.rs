//! 独立于 KCP 字节流定义 TiangZ 带认证的 KCP Session 信封。 / Defines TiangZ's authenticated KCP session envelope independently from the KCP stream itself.

pub const PROTOCOL_VERSION: u8 = 1;
pub const HELLO: u8 = 1;
pub const CHALLENGE: u8 = 2;
pub const CONNECT: u8 = 3;
pub const ACCEPT: u8 = 4;
pub const DATA: u8 = 5;
pub const CLOSE: u8 = 6;
pub const HELLO_BYTES: usize = 14;
pub const CHALLENGE_BYTES: usize = 26;
pub const ACCEPT_BYTES: usize = 10;
pub const DATA_HEADER_BYTES: usize = 10;
pub const CLOSE_BYTES: usize = 14;

/// 按小端读取 4 字节无符号整数；越界或偏移溢出时返回 None。 / Reads a little-endian u32; returns None on out-of-bounds or offset overflow.
pub fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

/// 按小端读取 8 字节无符号整数；越界或偏移溢出时返回 None。 / Reads a little-endian u64; returns None on out-of-bounds or offset overflow.
pub fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(slice))
}

pub fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_helpers_return_none_on_out_of_bounds_or_offset_overflow() {
        let mut buf = [0_u8; 12];
        write_u32(&mut buf, 0, 0x1234_5678);
        write_u64(&mut buf, 4, 0x0102_0304_0506_0708);

        assert_eq!(read_u32(&buf, 0), Some(0x1234_5678));
        assert_eq!(read_u64(&buf, 4), Some(0x0102_0304_0506_0708));
        assert_eq!(read_u32(&buf, 9), None);
        assert_eq!(read_u64(&buf, 5), None);
        assert_eq!(read_u32(&buf, usize::MAX - 2), None);
        assert_eq!(read_u64(&buf, usize::MAX - 4), None);
    }
}
