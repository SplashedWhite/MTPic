<p align="center">
  <img src="assets/mtpic-icon.svg" width="96" height="96" alt="MTPic 图标" />
</p>

<h1 align="center">MTPic</h1>

<p align="center">
  Windows 上的 Android 手机照片备份工具
</p>
<p align="center">
  通过 USB/MTP 读取照片和视频，增量导入到电脑，不需要 ADB，也不依赖云服务。
</p>
<div align="center">
![Tauri 2](https://img.shields.io/badge/Tauri-2.x-blue?logo=tauri)
![Svelte 5](https://img.shields.io/badge/Svelte-5-FF3E00?logo=svelte&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)
![License](https://img.shields.io/badge/License-MIT-yellow)

</div>


---

MTPic 直接使用 Windows WPD（Windows Portable Devices）访问 Android 手机公开的 MTP 内容。它面向“把手机中的照片和视频可靠地保存到电脑”这一件事设计，不经过资源管理器的复制界面，也不会在手机上删除、移动或写入文件。

> [!IMPORTANT]
> 当前版本为 **0.1.0**，面向 Windows 10/11 x64 与 Android MTP。安装包暂未进行代码签名，不支持 iPhone、ADB、手机端删除、双向同步或多设备并行导入。

## 功能特点

- 自动识别 Windows 当前可见的 Android MTP 设备。
- 浏览内部存储和 SD 卡中的目录，默认选择 `DCIM`、`Pictures`、`Movies` 和 `Download`。
- 导入常见图片、截图和视频，并保留手机上的相对目录结构。
- 使用 WPD `GetStream` 直接读取媒体流，每台手机始终只开启一个传输流。
- 根据设备、对象、路径、大小、日期和本地文件状态执行保守的增量判断。
- 使用临时文件、大小校验和无覆盖重命名保护未完成文件。
- 支持暂停、取消、断线恢复、失败记录和失败文件重试。
- 自动处理 Windows 非法文件名、保留名称、同名文件和过长文件名。
- 数据库、日志和媒体文件全部保存在本机，应用运行期间不主动发起网络请求。

![screenshot1](assets/Screenshot1.png)

![screenshot1](assets/Screenshot2.png)

## 快速开始

### 1. 安装应用

从项目的 Releases 页面下载 `MTPic_<版本>_x64-setup.exe` 并运行。当前本地构建生成的安装包位于：

```text
target\release\bundle\nsis\MTPic_0.1.0_x64-setup.exe
```

安装程序按当前 Windows 用户安装。电脑缺少 WebView2 时，安装程序会引导完成安装。

### 2. 连接手机

1. 使用支持数据传输的 USB 线连接 Android 手机和电脑。
2. 解锁手机屏幕。
3. 在手机的 USB 选项中选择“文件传输”或“MTP”。
4. 如果手机弹出访问确认，请允许电脑读取文件。

### 3. 开始备份

1. 在 MTPic 中选择检测到的手机。
2. 选择需要扫描的手机目录，并决定是否包含照片和视频。
3. 选择电脑上的保存位置。
4. 点击“扫描照片和视频”，确认文件数量和总容量。
5. 开始导入；导入期间可以暂停或取消。

导出后的目录结构固定为：

```text
用户选择的目录\
└─ 手机名称\
   └─ 存储名称\
      ├─ DCIM\Camera\IMG_0001.jpg
      ├─ Pictures\Screenshots\Screenshot_0001.png
      └─ Movies\VID_0001.mp4
```

MTPic 不会把数据库、缩略图或应用配置写入照片备份目录。

## 支持的媒体格式

| 类型 | 扩展名 |
| --- | --- |
| 图片 | `jpg`、`jpeg`、`png`、`heic`、`heif`、`webp`、`gif`、`bmp`、`tif`、`tiff`、`dng` |
| 视频 | `mp4`、`mov`、`3gp`、`m4v`、`mkv`、`avi`、`webm` |

媒体判断同时参考 WPD 提供的内容类型和文件扩展名。扫描会递归跳过隐藏目录，以及 `.thumbnails`、`thumbnails`、`.trash`、`.trashed`、`cache`、`.cache`、`.shareTemp` 等缓存目录。

## 增量备份与同名文件

MTPic 的原则是：**身份不明确时允许产生重复文件，也不冒险错误跳过或覆盖文件。**

文件只会在以下信息能够强匹配时被视为“已经导入”：

1. 同一设备和持久对象 ID，大小及可用日期没有变化，并且目标文件存在、大小一致；或
2. 同一设备、存储、规范化相对路径、大小和可用日期一致，并且目标文件存在、大小一致。

如果元数据缺失、互相冲突或本地文件已经变化，MTPic 会重新导入。目标名称已经存在但无法确认是同一文件时，新文件会使用类似下面的名称：

```text
IMG_0001__dup-a1b2c3d4.jpg
```

已有文件不会被覆盖。

## 传输安全与恢复

每个文件按以下顺序处理：

```text
登记 transferring 状态
        ↓
写入 .mtpic-<任务>.partial
        ↓
核对实际写入大小
        ↓
关闭文件并无覆盖重命名
        ↓
登记 completed 状态
```

- 已经完成的文件不会因暂停、取消或拔线而损坏。
- 暂停在当前文件完成后生效。
- 取消在下一个数据块边界生效，并删除当前临时文件。
- 传输中断后，当前文件会从头重新读取，不进行不可靠的 MTP 流续传。
- 启动恢复只处理数据库明确登记的临时文件，不会扫描并删除其他 `.partial` 文件。
- 单文件瞬时错误会重试两次；仍然失败时记录原因并继续处理其他文件。
- 设备断开或权限丢失会暂停整批任务，重新连接后由用户确认继续。

MTPic 首版校验实际文件大小，不会在手机端计算完整文件哈希，也不会额外解析 EXIF。照片和视频的原始内容及内嵌元数据不会被重新编码。

## 本地数据与隐私

| 内容 | 默认位置 |
| --- | --- |
| 导入记录数据库 | `%LOCALAPPDATA%\MTPic\mtpic.sqlite` |
| 运行日志 | `%LOCALAPPDATA%\MTPic\logs\` |
| 照片和视频 | 用户在界面中选择的备份目录 |

SQLite 数据库只记录设备身份、源文件身份、目标路径、任务状态和错误信息，不保存照片、视频或缩略图。数据库使用 WAL 和版本化迁移。

卸载应用不会删除用户已经导出的媒体文件。需要彻底清理本地记录时，可以在退出 MTPic 后手动删除 `%LOCALAPPDATA%\MTPic`。

## 常见问题

### 检测不到手机

- 确认手机已经解锁，而不是停留在锁屏界面。
- 确认 USB 模式为“文件传输 / MTP”，不是“仅充电”。
- 尝试更换支持数据传输的线缆或电脑 USB 接口。
- 在 Windows 资源管理器中确认“此电脑”下能够看到手机。
- 重新插拔手机；必要时在 Windows 设备管理器中重新加载便携设备驱动。

### 能看到手机，但扫描不到照片

- 展开“来源”目录树，手动选择照片所在目录。
- 确认至少勾选了“照片”或“视频”。
- 部分应用会把媒体放在非标准目录，或者只保存在应用的受保护数据区域；后者不会通过 MTP 公开。
- 隐藏目录和已知缓存目录会被自动排除。

### 导入速度较慢

MTP 性能会受到手机存储、USB 接口、数据线、文件数量和手机驱动影响。大量小文件通常比少量大文件需要更多协议往返。导入时建议保持手机解锁，不要同时使用资源管理器或其他同步工具访问同一台手机。

### 重新连接后出现重复文件

如果手机固件升级、驱动变化或设备提供的稳定身份发生变化，MTPic 会把它视为新设备。元数据不足时也会选择重新导入。这是为了避免把未备份文件错误判断为已完成。

### Windows 提示应用来源未知

当前安装包没有代码签名，因此 Windows SmartScreen 可能显示警告。请只运行来自可信构建环境或项目正式发布页面的安装包，并在安装前核对发布方提供的 SHA-256。

## 当前支持范围

| 项目 | 状态 |
| --- | --- |
| Windows 10/11 x64 | 支持 |
| Android MTP | 支持 |
| 内部存储与设备公开的 SD 卡 | 支持 |
| 单设备、单扫描或导入任务 | 支持 |
| iPhone / Apple Mobile Device | 不支持 |
| ADB | 不使用 |
| ARM64 Windows 安装包 | 暂不提供 |
| 手机端删除、移动或写入 | 不支持 |
| 双向同步、云同步、相册管理 | 不支持 |
| 自动更新与代码签名 | 暂不提供 |

不同品牌手机的 MTP 驱动实现存在差异。正式使用前建议先导入少量文件，确认目录、时间和文件大小符合预期，再进行大批量备份。

## 技术架构

```text
Svelte + TypeScript 界面
          │
          │ Tauri commands / 有序 Channel 事件
          ▼
Rust 任务与导入引擎
          │
          ├─ mtpic-core：路径、过滤、增量判断、SQLite、恢复
          │
          └─ mtpic-wpd：专用 MTA 线程上的 Windows WPD/COM
                         │
                         ▼
                   Android MTP 设备
```

所有 WPD/COM 对象都由一个专用 MTA 线程创建和使用，其他线程只交换 Rust 自有数据。同一时间只允许一个活动设备和一个扫描或导入任务，避免并发访问导致部分手机驱动失去响应。

工作区组成：

| 目录 | 职责 |
| --- | --- |
| `crates/mtpic-core` | 核心类型、媒体过滤、路径规则、增量判断、SQLite 与恢复 |
| `crates/mtpic-wpd` | Windows WPD/COM 适配、设备枚举、目录扫描和媒体流传输 |
| `crates/mtpic-lab` | 不依赖桌面界面的 WPD 技术验证命令行工具 |
| `src-tauri` | Tauri 后端、任务管理、事件 Channel、安装配置与日志 |
| `src` | Svelte + TypeScript 用户界面 |

## 参与开发

欢迎提issue，直接说一下要求和问题即可。

目前个人用的是小米手机，其他手机不是很清楚。但是应该是大同小异的，安卓手机应该都没问题。

当然如果有能力的话，提交问题时，建议附上：

- Windows 版本。
- 手机品牌、型号和 Android 版本。
- 手机使用的 USB 模式。
- 可复现步骤。
- `%LOCALAPPDATA%\MTPic\logs` 中对应时间段的日志；提交前请检查并移除不希望公开的路径或设备信息。

请不要上传用户照片、视频、SQLite 数据库或包含隐私的完整目录清单。

## 真机验收建议

在长期使用前，建议至少完成一次以下测试：

1. 导入一张照片，确认能够正常打开且大小一致。
2. 导入一组照片和视频，确认输出目录结构符合预期。
3. 再次扫描，确认已完成文件会被跳过。
4. 导入过程中拔线，确认已完成文件保持完好。
5. 重新连接同一手机并继续，确认当前文件从头重传。
6. 测试锁屏、仅充电模式、特殊文件名、同名文件和大于 4 GiB 的视频。
7. 使用至少 1,000 个混合大小文件进行一次稳定性测试。

## 开发环境

需要安装：

- Windows 10 或 Windows 11 x64。
- Visual Studio 2022 Build Tools，并选择 **Desktop development with C++**。
- Windows 10/11 SDK。
- Rust stable MSVC 工具链；仓库中的 `rust-toolchain.toml` 会选择 `x86_64-pc-windows-msvc`。
- Node.js 20.19 或更高版本（使用 Node.js 22 时需要 22.12 或更高版本）。
- pnpm 10。

安装前端依赖：

```powershell
pnpm install
```

启动开发版本：

```powershell
pnpm tauri dev
```

只运行前端开发服务器：

```powershell
pnpm dev
```

浏览器环境没有 Tauri/WPD 后端，只适合检查静态样式；完整功能需要通过 `pnpm tauri dev` 运行。

## 测试与构建

运行 Rust 测试和严格静态检查：

```powershell
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

检查并构建前端：

```powershell
pnpm check
pnpm build
```

生成 Windows x64 NSIS 安装包：

```powershell
pnpm tauri build
```

主要构建产物：

```text
target\release\mtpic.exe
target\release\bundle\nsis\MTPic_0.1.0_x64-setup.exe
```

安装方式为 `currentUser`。安装包未签名、不包含自动更新，并会在需要时引导安装 WebView2。

## WPD 命令行验证工具

`mtpic-lab` 使用与桌面应用相同的 WPD 和导入引擎，适合排查设备兼容性或执行真机稳定性测试。

列出设备：

```powershell
cargo run -p mtpic-lab -- devices
```

列出默认来源目录：

```powershell
cargo run -p mtpic-lab -- folders
```

扫描并输出导入摘要：

```powershell
cargo run -p mtpic-lab -- scan --destination D:\PhoneBackup
```

按 WPD 对象 ID 拉取单个文件：

```powershell
cargo run -p mtpic-lab -- pull `
  --object-id "<WPD_OBJECT_ID>" `
  --output D:\PhoneBackup\sample.jpg `
  --size 1234567
```

导入前 1,000 个待处理文件：

```powershell
cargo run -p mtpic-lab -- import `
  --destination D:\PhoneBackup `
  --limit 1000
```

连接多台设备时，先从 `devices` 输出中复制设备 `key`，再添加：

```powershell
--device "<DEVICE_KEY>"
```

如果只连接一台设备，可以省略 `--device`。

## 许可证

MTPic 采用 [MIT License](LICENSE)，版权所有 © 2026 SplashedWhite。

界面内置的 Inter 字体使用 SIL Open Font License 1.1，许可证文件位于 `public/licenses/Inter-OFL.txt`。

Rust、Tauri、Svelte、NSIS 等第三方组件的版本、许可证文本及 MPL-2.0 组件源码地址统一记录在 [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt)。运行 `pnpm licenses:generate` 会根据当前锁文件和已安装依赖重新生成该文件；`pnpm build` 和 `pnpm tauri build` 会自动执行生成步骤。

项目许可证、Inter 字体许可证和第三方声明都会随 Windows NSIS 安装包分发。
