# Technical Spec: Samsung USB Bulk Transfer Protocol (DNW Standard)

## Purpose
Implement a standard USB bulk transfer utility in Rust using `rusb` for communicating with Samsung development boards and devices in USB Download / Diagnostic mode.

## USB Identification
- Vendor ID: `0x04E8`
- Product ID: `0x1234`

## Packet Framing Rules (DNW Open Protocol)
When sending a firmware image buffer `&[u8]` over the Bulk OUT endpoint, wrap the data in the standard open-source DNW frame:
1. **Load Address (4 bytes):** `u32` in Little Endian (`to_le_bytes()`).
2. **Total Size (4 bytes):** `u32` in Little Endian representing `8 + data.len() + 2`.
3. **Payload (`data.len()` bytes):** The raw byte slice provided by the caller.
4. **Checksum (2 bytes):** `u16` in Little Endian calculated as the wrapping sum of all bytes in `data` (`data.iter().fold(0u16, |acc, &b| acc.wrapping_add(b as u16))`).

## Constraints
- Only implement the packet serializer and USB bulk write/poll functions.
- Do not hardcode device-specific binaries or bootloader stages; accept generic `&[u8]` buffers from the user.
