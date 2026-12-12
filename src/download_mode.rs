use serialport::{ClearBuffer, SerialPort, SerialPortType};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const SAMSUNG_VENDOR_ID: u16 = 0x04e8;
const REQUEST_SIZE: usize = 1024;
const RESPONSE_HEADER_SIZE: usize = 8;
const PIT_BLOCK_SIZE: usize = 500;
const MAX_PIT_SIZE: usize = 1024 * 1024;
const PIT_MAGIC: u32 = 0x1234_9876;
const PIT_HEADER_SIZE: usize = 28;
const PIT_ENTRY_SIZE: usize = 132;
const SESSION_SETUP_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct DownloadPort {
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PitPartition {
    pub name: String,
    pub binary_type: String,
    pub device_type: String,
    pub block_size: u32,
    pub block_count: u32,
}

impl PitPartition {
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.block_size) * u64::from(self.block_count)
    }
}

#[derive(Clone, Debug)]
pub struct DownloadModeReport {
    pub port_name: String,
    pub protocol_version: u16,
    pub com_tar2: String,
    pub cpu_bootloader_id: String,
    pub partitions: Vec<PitPartition>,
}

pub fn list_samsung_ports() -> Result<Vec<DownloadPort>, String> {
    let ports = serialport::available_ports()
        .map_err(|error| format!("Không thể liệt kê cổng COM: {error}"))?;

    Ok(ports
        .into_iter()
        .filter_map(|port| {
            let SerialPortType::UsbPort(usb) = port.port_type else {
                return None;
            };
            let samsung_name = usb
                .manufacturer
                .as_deref()
                .into_iter()
                .chain(usb.product.as_deref())
                .any(|value| value.to_ascii_lowercase().contains("samsung"));
            if usb.vid != SAMSUNG_VENDOR_ID && !samsung_name {
                return None;
            }

            let description = [usb.manufacturer.as_deref(), usb.product.as_deref()]
                .into_iter()
                .flatten()
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let detail = if description.is_empty() {
                format!("USB {:04X}:{:04X}", usb.vid, usb.pid)
            } else {
                format!("{description} ({:04X}:{:04X})", usb.vid, usb.pid)
            };
            Some(DownloadPort {
                name: port.port_name.clone(),
                label: format!("{} — {detail}", port.port_name),
            })
        })
        .collect())
}

pub fn read_device(port_name: &str) -> Result<DownloadModeReport, String> {
    let mut client = open_samsung_port(port_name)?;
    let protocol_version = client.begin_session()?;
    let report_result = read_pit(&mut client).map(|pit| DownloadModeReport {
        port_name: port_name.to_owned(),
        protocol_version,
        com_tar2: describe_id(&pit.com_tar2),
        cpu_bootloader_id: describe_id(&pit.cpu_bootloader_id),
        partitions: pit.partitions,
    });

    let close_result = client.exchange(0x67, 0, &[], 0x67);
    match (report_result, close_result) {
        (Ok(report), Ok(_)) => Ok(report),
        (Ok(_), Err(error)) => Err(format!(
            "Đã đọc dữ liệu nhưng không xác nhận được lệnh đóng phiên (không yêu cầu khởi động lại): {error}"
        )),
        (Err(error), Ok(_)) => Err(error),
        (Err(error), Err(close_error)) => Err(format!(
            "{error}\nNgoài ra không xác nhận được lệnh đóng phiên: {close_error}"
        )),
    }
}

pub fn exit_download_mode(port_name: &str) -> Result<(), String> {
    let mut client = open_samsung_port(port_name)?;
    client.begin_session()?;
    client.exchange(0x67, 0, &[], 0x67)?;
    client.send_command(0x67, 1, &[])?;
    Ok(())
}

fn open_samsung_port(port_name: &str) -> Result<OdinSerialClient, String> {
    if !list_samsung_ports()?
        .iter()
        .any(|port| port.name == port_name)
    {
        return Err(
            "Cổng đã chọn không còn được nhận diện là cổng USB Samsung; hãy quét lại.".to_owned(),
        );
    }

    let port = serialport::new(port_name, 115_200)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|error| {
            format!(
                "Không mở được {port_name}. Hãy kiểm tra Samsung USB Driver và bảo đảm không ứng dụng nào đang giữ cổng: {error}"
            )
        })?;
    port.clear(ClearBuffer::All)
        .map_err(|error| format!("Không thể xóa dữ liệu đệm của {port_name}: {error}"))?;
    Ok(OdinSerialClient {
        port,
        buffered: Vec::new(),
    })
}

struct OdinResponse {
    id: u32,
    ack: i32,
}

struct OdinSerialClient {
    port: Box<dyn SerialPort>,
    buffered: Vec<u8>,
}

impl OdinSerialClient {
    fn begin_session(&mut self) -> Result<u16, String> {
        self.handshake()?;
        let response = self.exchange(0x64, 0, &[5], 0x64)?;
        let protocol_version = if response.ack == 0 {
            1
        } else {
            (((response.ack as u32) >> 16) & 0x7fff) as u16
        };
        std::thread::sleep(SESSION_SETUP_DELAY);

        if protocol_version >= 2 {
            let response = self.exchange(0x64, 5, &[1_048_576], 0x64)?;
            if response.ack != 0 {
                return Err(format!(
                    "Thiết bị từ chối thiết lập kích thước gói giao thức (mã {}).",
                    response.ack
                ));
            }
        }

        Ok(protocol_version)
    }

    fn handshake(&mut self) -> Result<(), String> {
        self.port
            .write_all(b"ODIN")
            .map_err(|error| format!("Không gửi được bắt tay Odin: {error}"))?;
        self.port
            .flush()
            .map_err(|error| format!("Không hoàn tất bắt tay Odin: {error}"))?;

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut response = Vec::new();
        while Instant::now() < deadline && response.len() < 1024 {
            let mut chunk = [0_u8; 64];
            match self.port.read(&mut chunk) {
                Ok(0) => continue,
                Ok(count) => {
                    response.extend_from_slice(&chunk[..count]);
                    if valid_handshake_response(&response) {
                        return Ok(());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {}
                Err(error) => {
                    return Err(format!("Lỗi đọc bắt tay Odin: {error}"));
                }
            }
        }

        let received = String::from_utf8_lossy(&response);
        Err(if response.is_empty() {
            "Không nhận được phản hồi LOKE sau lệnh ODIN. Hãy xác nhận đây là cổng Samsung Odin/VCOM của điện thoại đang ở Download Mode.".to_owned()
        } else {
            format!("Bắt tay Odin không hợp lệ (nhận {received:?}, cần LOKE).")
        })
    }

    fn exchange(
        &mut self,
        command: u32,
        subcommand: u32,
        integers: &[u32],
        expected_id: u32,
    ) -> Result<OdinResponse, String> {
        self.send_command(command, subcommand, integers)?;

        let header = self.read_exact(RESPONSE_HEADER_SIZE, Duration::from_secs(3))?;
        let response = OdinResponse {
            id: u32::from_le_bytes(header[0..4].try_into().expect("fixed response header")),
            ack: i32::from_le_bytes(header[4..8].try_into().expect("fixed response header")),
        };
        if response.id == u32::MAX {
            return Err("Bootloader từ chối yêu cầu đọc.".to_owned());
        }
        if response.id != expected_id {
            return Err(format!(
                "Phản hồi không đúng giao thức (nhận 0x{:08X}, cần 0x{expected_id:08X}).",
                response.id
            ));
        }
        if response.ack < 0 {
            return Err(format!(
                "Bootloader trả về mã lỗi {} cho yêu cầu đọc.",
                response.ack
            ));
        }
        Ok(response)
    }

    fn send_command(
        &mut self,
        command: u32,
        subcommand: u32,
        integers: &[u32],
    ) -> Result<(), String> {
        let request = build_request(command, subcommand, integers);
        self.port
            .write_all(&request)
            .map_err(|error| format!("Không gửi được lệnh Download Mode: {error}"))?;
        self.port
            .flush()
            .map_err(|error| format!("Không hoàn tất lệnh Download Mode: {error}"))?;
        Ok(())
    }

    fn read_exact(&mut self, length: usize, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        while self.buffered.len() < length {
            if Instant::now() >= deadline {
                return Err(format!(
                    "Hết thời gian chờ phản hồi Download Mode (đã nhận {} / {length} byte).",
                    self.buffered.len()
                ));
            }
            let mut chunk = [0_u8; 512];
            match self.port.read(&mut chunk) {
                Ok(0) => continue,
                Ok(count) => self.buffered.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    continue;
                }
                Err(error) => {
                    return Err(format!("Lỗi đọc phản hồi Download Mode: {error}"));
                }
            }
        }
        Ok(self.buffered.drain(..length).collect())
    }
}

fn build_request(command: u32, subcommand: u32, integers: &[u32]) -> [u8; REQUEST_SIZE] {
    let mut request = [0_u8; REQUEST_SIZE];
    request[0..4].copy_from_slice(&command.to_le_bytes());
    request[4..8].copy_from_slice(&subcommand.to_le_bytes());
    for (index, value) in integers.iter().take(9).enumerate() {
        let offset = 8 + index * 4;
        request[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    request
}

fn valid_handshake_response(response: &[u8]) -> bool {
    response.windows(4).any(|window| window == b"LOKE")
}

#[derive(Debug)]
struct PitData {
    com_tar2: [u8; 8],
    cpu_bootloader_id: [u8; 8],
    partitions: Vec<PitPartition>,
}

fn read_pit(client: &mut OdinSerialClient) -> Result<PitData, String> {
    let size_response = client.exchange(0x65, 1, &[], 0x65)?;
    let pit_size = usize::try_from(size_response.ack)
        .map_err(|_| "Kích thước PIT thiết bị trả về không hợp lệ.".to_owned())?;
    if !(PIT_HEADER_SIZE..=MAX_PIT_SIZE).contains(&pit_size) {
        return Err(format!(
            "Kích thước PIT thiết bị trả về không hợp lệ: {pit_size} byte."
        ));
    }

    let mut pit_bytes = Vec::with_capacity(pit_size);
    let block_count = pit_size.div_ceil(PIT_BLOCK_SIZE);
    for block_index in 0..block_count {
        client.send_command(0x65, 2, &[block_index as u32])?;
        let block_length = (pit_size - pit_bytes.len()).min(PIT_BLOCK_SIZE);
        pit_bytes.extend(client.read_exact(block_length, Duration::from_secs(5))?);
    }
    client.exchange(0x65, 3, &[], 0x65)?;
    parse_pit(&pit_bytes)
}

fn parse_pit(bytes: &[u8]) -> Result<PitData, String> {
    if bytes.len() < PIT_HEADER_SIZE {
        return Err("Dữ liệu PIT quá ngắn.".to_owned());
    }
    let magic = read_u32(bytes, 0);
    if magic != PIT_MAGIC {
        return Err(format!("PIT không hợp lệ (magic 0x{magic:08X})."));
    }
    let entry_count = read_u32(bytes, 4) as usize;
    if entry_count == 0 || entry_count > 512 {
        return Err(format!("Số mục PIT không hợp lệ: {entry_count}."));
    }
    let expected_size = PIT_HEADER_SIZE + entry_count * PIT_ENTRY_SIZE;
    if bytes.len() < expected_size {
        return Err(format!(
            "PIT bị thiếu dữ liệu (cần {expected_size} byte, nhận {}).",
            bytes.len()
        ));
    }

    let mut com_tar2 = [0_u8; 8];
    com_tar2.copy_from_slice(&bytes[8..16]);
    let mut cpu_bootloader_id = [0_u8; 8];
    cpu_bootloader_id.copy_from_slice(&bytes[16..24]);
    let mut partitions = Vec::with_capacity(entry_count);
    for index in 0..entry_count {
        let offset = PIT_HEADER_SIZE + index * PIT_ENTRY_SIZE;
        let entry = &bytes[offset..offset + PIT_ENTRY_SIZE];
        let binary_type = match read_u32(entry, 0) {
            0 => "AP",
            1 => "CP",
            _ => "Khác",
        };
        let device_type = match read_u32(entry, 4) {
            0 => "OneNAND",
            1 => "FAT",
            2 => "MMC",
            _ => "Khác",
        };
        partitions.push(PitPartition {
            name: read_c_string(&entry[36..68]),
            binary_type: binary_type.to_owned(),
            device_type: device_type.to_owned(),
            block_size: read_u32(entry, 20),
            block_count: read_u32(entry, 24),
        });
    }
    Ok(PitData {
        com_tar2,
        cpu_bootloader_id,
        partitions,
    })
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("validated PIT field"),
    )
}

fn read_c_string(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

fn describe_id(bytes: &[u8; 8]) -> String {
    if bytes
        .iter()
        .all(|byte| *byte == 0 || (0x20..=0x7e).contains(byte))
    {
        read_c_string(bytes)
    } else {
        bytes
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join("")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_request, parse_pit, valid_handshake_response, PIT_ENTRY_SIZE, PIT_HEADER_SIZE,
        PIT_MAGIC, REQUEST_SIZE,
    };

    #[test]
    fn accepts_complete_odin_handshake_response() {
        assert!(valid_handshake_response(b"LOKE"));
        assert!(valid_handshake_response(b"FAILunknown commandLOKE"));
        assert!(!valid_handshake_response(b"FAILunknown command"));
        assert!(!valid_handshake_response(b"OK"));
    }

    #[test]
    fn parses_pit_partition_metadata() {
        let mut bytes = vec![0_u8; PIT_HEADER_SIZE + PIT_ENTRY_SIZE];
        bytes[0..4].copy_from_slice(&PIT_MAGIC.to_le_bytes());
        bytes[4..8].copy_from_slice(&1_u32.to_le_bytes());
        bytes[8..16].copy_from_slice(b"TAR2\0\0\0\0");
        bytes[16..24].copy_from_slice(b"CPU123\0\0");
        let entry = PIT_HEADER_SIZE;
        bytes[entry..entry + 4].copy_from_slice(&0_u32.to_le_bytes());
        bytes[entry + 4..entry + 8].copy_from_slice(&2_u32.to_le_bytes());
        bytes[entry + 20..entry + 24].copy_from_slice(&4096_u32.to_le_bytes());
        bytes[entry + 24..entry + 28].copy_from_slice(&256_u32.to_le_bytes());
        bytes[entry + 36..entry + 44].copy_from_slice(b"boot\0\0\0\0");

        let pit = parse_pit(&bytes).unwrap();

        assert_eq!(pit.partitions.len(), 1);
        assert_eq!(pit.partitions[0].name, "boot");
        assert_eq!(pit.partitions[0].device_type, "MMC");
        assert_eq!(pit.partitions[0].size_bytes(), 4096 * 256);
        assert_eq!(pit.cpu_bootloader_id, *b"CPU123\0\0");
    }

    #[test]
    fn begin_session_uses_supported_protocol_version() {
        let request = build_request(0x64, 0, &[5]);

        assert_eq!(&request[..12], &[0x64, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0]);
        assert_eq!(request.len(), REQUEST_SIZE);
    }

    #[test]
    fn normal_reboot_command_uses_exit_download_subcommand() {
        let request = build_request(0x67, 1, &[]);

        assert_eq!(&request[..8], &[0x67, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn rejects_invalid_or_truncated_pit_data() {
        assert!(parse_pit(&[]).unwrap_err().contains("quá ngắn"));

        let mut bytes = vec![0_u8; PIT_HEADER_SIZE];
        bytes[0..4].copy_from_slice(&PIT_MAGIC.to_le_bytes());
        bytes[4..8].copy_from_slice(&1_u32.to_le_bytes());
        assert!(parse_pit(&bytes).unwrap_err().contains("bị thiếu"));
    }
}

pub fn force_eub_mode(port_name: &str) -> Result<(), String> {
    let mut client = open_samsung_port(port_name)?;
    client.begin_session()?;
    client.exchange(0x67, 0, &[], 0x67)?;
    client.send_command(0x67, 3, &[])?;
    Ok(())
}