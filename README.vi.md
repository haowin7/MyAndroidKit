# MyAndroidKit

[English](./README.md) | Tiếng Việt

MyAndroidKit là tiện ích desktop nhỏ chạy trên Windows để quản lý thiết bị Android mà bạn sở hữu hoặc được phép quản trị. Ứng dụng được viết bằng Rust, dùng giao diện desktop native; không cần Python để chạy file đã biên dịch.

Giao diện có thể chuyển đổi giữa tiếng Việt và tiếng Anh. MyAndroidKit được phát hành theo giấy phép MIT; xem [LICENSE](./LICENSE).

Tải file thực thi Windows mới nhất tại trang [GitHub Releases](https://github.com/haowin7/MyAndroidKit/releases/latest).

## Yêu cầu

- Windows 10 trở lên
- Rust và Cargo nếu muốn biên dịch từ mã nguồn
- Font Segoe UI của Windows (`C:\Windows\Fonts\segoeui.ttf`) để hiển thị tiếng Việt
- Cáp USB và bật USB debugging để dùng các chức năng ADB
- Kết nối Internet trong lần cài Platform Tools đầu tiên

Người dùng không cần cài ADB riêng. Trong thẻ **Thiết bị**, chọn **Tải và cài ADB + Fastboot**. MyAndroidKit tải trực tiếp file ZIP Windows Platform Tools chính thức từ Google qua HTTPS, kiểm tra các file cần thiết rồi cài vào `%LOCALAPPDATA%\MyAndroidKit\platform-tools`. Chỉ cần thực hiện một lần. ADB/Fastboot không được đóng gói hoặc phân phối lại cùng MyAndroidKit. Duyệt file MTP không cần ADB.

## Biên dịch và chạy

Cài Rust cho Windows và Visual C++ Build Tools, sau đó nhấp đúp `build.bat` hoặc chạy:

```powershell
cargo build --release
```

`build.bat` tạo `MyAndroidKit.exe` trong thư mục dự án (còn đầu ra Cargo nằm trong `target\release`). Chạy trực tiếp `MyAndroidKit.exe`, không cần file `.bat` để mở ứng dụng. Đây là ứng dụng GUI và không mở cửa sổ console. Người dùng cuối không cần Python, Rust hoặc cài ADB riêng để chạy MyAndroidKit.

Khi khởi động, ứng dụng dùng font Segoe UI có sẵn trên Windows để hiển thị dấu tiếng Việt mà không cần đóng gói hoặc cài thêm font. `build.bat` chỉ là tiện ích dành cho nhà phát triển khi biên dịch mã Rust.

Kết nối điện thoại, bật **Tùy chọn nhà phát triển > Gỡ lỗi USB**, rồi chấp nhận yêu cầu cấp quyền RSA trên điện thoại. Chọn thiết bị có trạng thái `device` trước khi dùng các chức năng ADB. Nếu không nhận thiết bị, hãy cài driver USB phù hợp và nhấn **Làm mới thiết bị**.

## Các chức năng

- Tìm thiết bị ADB và các thao tác quản lý Android; trình đọc MTP và Download Mode không sử dụng ADB
- Giám sát CPU, RAM, bộ nhớ /data, pin và thông tin thiết bị (SoC, Android, bản vá bảo mật, kernel) qua ADB; tự làm mới mỗi 1 giây khi mở tab
- Gói full scrcpy v5.1 được nhúng trực tiếp vào MyAndroidKit.exe; khởi động tự giải nén và chạy H.264/chuột/bàn phím; không cần tải scrcpy riêng
- Điều khiển native trong app cho phím Quay lại, Trang chủ, Đa nhiệm, Nguồn và Âm lượng; ADB scrcpy đầy đủ vẫn giữ cho video và thao tác chuột/bàn phím phức tạp
- Tải và cài Android Platform Tools chính thức của Google chỉ bằng một thao tác
- Khởi động lại Android, vào Download Mode, bootloader, FastbootD, Recovery hoặc EDL; khởi động mềm lại Android framework
- Liệt kê ứng dụng (mặc định là ứng dụng người dùng); vô hiệu hóa, khôi phục và gỡ cài đặt gói cho Android user 0
- Cài APK, gửi và tải file
- Chạy ADB sideload gói ZIP từ Recovery bằng Apply from ADB, có xác nhận trước khi gửi
- Lưu 500 dòng logcat mới nhất và chụp ảnh màn hình thiết bị
- Đặt tỷ lệ hoạt ảnh Android thành 0.5x hoặc khôi phục về 1x
- Đọc thông tin thiết bị MTP (nhà sản xuất, model, phiên bản MTP, serial, USB IDs), dung lượng lưu trữ, duyệt thư mục và tải lên/tải xuống file
- Đọc phiên Download Mode của Samsung theo cơ chế chỉ đọc qua cổng USB COM, gồm cả sơ đồ phân vùng PIT
- Thoát Samsung Download Mode bằng thao tác khởi động lại bình thường có xác nhận, không flash
- Chuyển đổi giao diện giữa tiếng Việt và tiếng Anh
- Phát hiện thiết bị Fastboot và kiểm tra root chỉ đọc
- Chạy tác vụ ADB, MTP và Download Mode ở nền để giao diện luôn phản hồi

## An toàn và giới hạn

- Debloat hỗ trợ `pm disable-user --user 0` và `pm enable --user 0` để vô hiệu hóa hoặc khôi phục. Nó cũng có thao tác `pm uninstall --user 0 <package>` với xác nhận; gỡ có thể xóa dữ liệu ứng dụng và ứng dụng cài bằng APK có thể phải cài lại. Vô hiệu hóa hoặc gỡ gói hệ thống có thể làm hỏng chức năng thiết bị; chỉ bật **Hiển thị ứng dụng hệ thống** nếu bạn hiểu rõ gói đó.
- Ứng dụng không mở khóa bootloader hoặc chạy lệnh root tùy ý. Flash và erase phân vùng Fastboot chỉ chạy theo file/partition do người dùng chọn và yêu cầu xác nhận; file hoặc partition không tương thích có thể xóa dữ liệu hoặc khiến thiết bị không khởi động được.
- Chế độ khởi động lại tùy thuộc thiết bị và nhà sản xuất. Download, bootloader, FastbootD, Recovery và EDL cần xác nhận; EDL có thể không được hỗ trợ và có thể cần công cụ dịch vụ của nhà sản xuất để thoát.
- Khởi động mềm sẽ khởi chạy lại zygote/framework Android và có thể đóng ứng dụng đang chạy; thiết bị có thể từ chối nếu không đủ quyền.
- Fastboot hiện chỉ phát hiện thiết bị đang ở bootloader; không có chức năng flash hay mở khóa.
- Tab Nâng cao có thể đọc thông tin Fastboot như serial, product/model, bootloader, secure/unlocked, slot hiện tại và biến `getvar all`; chỉ đọc, không flash hoặc mở khóa.
- Tab Nâng cao hỗ trợ reboot Fastboot, đổi active slot A/B, erase partition và flash file `.img/.bin` đã chọn; mọi thao tác ghi đều yêu cầu xác nhận vì có thể xóa dữ liệu hoặc làm thiết bị không khởi động được.
- Duyệt và truyền file MTP sử dụng hỗ trợ thiết bị của Windows. Mở khóa điện thoại và chọn **Truyền file / Android Auto** trong thông báo USB; thiết bị Samsung có thể yêu cầu xác nhận quyền truy cập dữ liệu riêng. Có thể dùng Explorer thay thế.
- MTP chỉ đọc các trường mà thiết bị cung cấp qua MTP cùng metadata lưu trữ/file; phiên bản MTP không nhất thiết là phiên bản hệ điều hành Android.
- Trình đọc Download Mode cần driver USB Samsung để hiển thị cổng COM Odin/VCOM. Công cụ thực hiện bắt tay `ODIN`/`LOKE`, đọc bảng PIT rồi đóng phiên mà không yêu cầu khởi động lại. Thao tác **Thoát Download Mode** riêng cần xác nhận, kết thúc phiên và yêu cầu khởi động lại bình thường mà không flash hoặc ghi phân vùng. Nếu không thấy cổng COM Samsung, ứng dụng không tự thay đổi driver; hãy cài driver USB Samsung chính thức rồi quét lại.
- Download Mode/PIT không cung cấp phiên bản Android hoặc bản vá bảo mật. CPU bootloader ID và loại lưu trữ PIT là mã định danh thô, không được xem là thông tin chipset hoặc model UFS chắc chắn.
- Android và nhà sản xuất có thể hạn chế cài đặt, quản lý gói, chụp ảnh màn hình và log. Ứng dụng hiển thị lỗi lệnh thay vì giả định thao tác thành công.
- Log và ảnh chụp màn hình có thể chứa thông tin riêng tư. Hãy xem lại trước khi chia sẻ.

## Ghi công

- [Android Platform Tools của Google](https://developer.android.com/tools/releases/platform-tools) cung cấp các binary chính thức `adb` và `fastboot` được MyAndroidKit tải xuống và sử dụng.
- [scrcpy](https://github.com/Genymobile/scrcpy) cung cấp engine chiếu màn hình nhúng và server Android. Scrcpy do Genymobile và các cộng tác viên phát triển theo giấy phép mã nguồn của dự án.
- [egui](https://github.com/emilk/egui) và [eframe](https://github.com/emilk/egui) cung cấp framework giao diện desktop.
- [mtp-rs](https://github.com/mtp-rs/mtp-rs) cung cấp truy cập thiết bị và file MTP.
- [nusb](https://github.com/kevinmehall/nusb) cung cấp tính năng phát hiện và truy cập thiết bị USB cho module Exynos/EUB.
- [rfd](https://github.com/PolyMeilex/rfd), [Tokio](https://tokio.rs/), [ureq](https://github.com/algesten/ureq), [zip](https://github.com/zip-rs/zip2), [bytes](https://github.com/tokio-rs/bytes) và [image](https://github.com/image-rs/image) cung cấp các chức năng hỗ trợ desktop, mạng, nén và xử lý ảnh.

## Kiểm tra khi phát triển

```powershell
cargo test
cargo build --release
```
