<div align="center">

<img src="assets/icons/logo-512.png" alt="Loupe 图标" width="96" height="96">

# Loupe

**Windows x64 原生截图、标注、贴图、长截图、录屏与离线 OCR 工具。**

[English](README.md) | 简体中文

[![License: GPL-3.0-only](https://img.shields.io/badge/license-GPL--3.0--only-blue.svg)](LICENSE)
[![Platform: Windows x64](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](#下载与快速上手)
[![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](#从源码构建)

</div>

Loupe 基于 Rust 2024、`windows-rs`、`tiny-skia` 与 DirectWrite 编写，发布版为单个静态链接 MSVC CRT 的可执行文件（约 5.3 MiB，体积预算 `<= 6 MiB`），不依赖外部 VC++ 运行库，待机 0% CPU，无账号、无遥测。截图、标注、隐私打码、录屏与离线 OCR 均在本机完成。

<div align="center">
<table>
  <tr>
    <td><img src="docs/images/settings-light.png" alt="Loupe 设置面板（浅色）" width="420"></td>
    <td><img src="docs/images/settings-dark.png" alt="Loupe 设置面板（深色）" width="420"></td>
  </tr>
  <tr>
    <td align="center">设置面板（浅色 · Achromatic Crystal）</td>
    <td align="center">设置面板（深色 · Achromatic Crystal）</td>
  </tr>
</table>
</div>

## 功能特性

### 截图与选区
- **精确采集**：支持自由框选、窗口吸附与 UI Automation（UIA）子控件吸附（`Tab` 开关控件吸附，滚轮沿 UIA 树逐级上溯）。内置 `13×13` 像素放大镜与实时 `HEX`/`RGB` 取色（`C` 复制色值，`Shift` 切换格式，`Alt+C` 复制屏幕坐标）。
- **SDR 与 HDR 屏幕**：SDR 走 GDI `BitBlt`，HDR 走 DXGI Desktop Duplication 读取 scRGB FP16 并按显示器 SDR 白点做色调映射，支持混合多屏拼接。
- **多种选区模式（`Q` 循环）**：矩形选区、自由套索、多边形透明抠图，以及 `Ctrl+点击` 多窗口组合透明截屏。
- **全局鼠标快截**：按住 `Win` 直接在屏幕任意处拖动，无需先进入截图覆盖层。左键拖动贴图、中键拖动复制图片、右键拖动复制 OCR 文字（可在「设置 -> 细节」开关）。
- **连续取图与复拍**：同一冻屏画面连续复制多处（`Ctrl+Enter`）、纵向拼接多处选区（`Ctrl+Shift+Enter`）、精确输入像素宽高（`Ctrl+G`）、按原窗口重复上一张矩形截图（`Ctrl+R`）、本次私密截图（`Ctrl+Shift+P` 跳过历史并禁用云功能），以及导出美化圆角阴影（`B`，`[` / `]` 调圆角）。
- **本地截图历史**：本地保留最近 20 张整屏截图，覆盖层内 `,` / `.` 翻看并支持重框选，提供独立窗口做 OCR 全文搜索。选区内的马赛克、模糊、纯色遮盖与智能擦除会在入库前烘进底图。

### 标注、7 种擦除/模糊模式与 15 类离线隐私打码
- **矢量标注**：矩形、椭圆、直线（直线 / 波浪线 / 多顶点折线）、5 种箭头样式、自由画笔、矩形与画笔荧光笔、序号/对勾/叉号徽标（5 种外观样式、5 种编号格式）、聚光灯、标注放大镜、文本（卡片底框、高对比描边、完整中文 IME 候选框定位）、橡皮擦与顶层水印。
- **7 种模糊与擦除模式（`M` 循环）**：像素马赛克、菱形马赛克、六边形马赛克、毛玻璃、高斯模糊、纯色遮盖（支持自动采样周边底色一键抹平）、智能擦除（内置双层金字塔 Telea FMM 算法，也支持按需下载约 27 MB 的离线 **MI-GAN** ONNX 模型，在 `--ocr-worker` 子进程运行）。
- **15 类离线隐私打码**：基于离线 OCR 与二维码结果的纯 Rust 本地扫描，识别并一键遮盖：大陆手机号、邮箱、18 位身份证、银行卡号、IPv4/IPv6/MAC、本机路径用户名、API 密钥/Token/JWT/Bearer/URL 查询密钥、微信/QQ 号、金额/订单号、车牌号、详细地址、二维码、头像、人脸与全文打码。

<div align="center">
  <img src="docs/images/toolbar-dark.png" alt="Loupe 悬浮液态玻璃标注工具栏与弹出层" width="660">
</div>

### 桌面贴图
- **多来源贴图**：支持将截图选区、剪贴板图片或文字、资源管理器选中项（默认 `` Alt+` `` 或可选 HKCU 右键菜单）、GIF / 动图 WebP 或实时窗口（`Alt+W`）贴到桌面。
- **完整贴图操作**：鼠标中心缩放、透明度调节、缩略图折叠（`R` / `M`）、鼠标点击穿透（`Ctrl+T`）、置顶开关（`T`）、锁定防误关（`L`）、边框阴影开关（`Y`）、旋转/翻转/灰度/反色/亮度调节与一键重置（`1`–`8`、`0`）、原位复拍对比（`F5`）、二次编辑标注（`Space`）、剪贴板替换（`Ctrl+V`）、隐藏当前或隐藏其余贴图（`B`/`V`）、摇晃隐藏其他贴图、跨虚拟桌面显示、贴图分组与重启自动恢复。
- **长图、文字与文件卡片**：超长贴图带右侧悬浮滚槽，按视口切片实现无上限高清放大；文字贴图缩放时按新字号重排且可直接拖选复制；文件与文件夹卡片双击打开，`Ctrl+拖动` 直接拖出原文件到其他程序。

### 长截图、原生录屏与步骤记录
- **滚动长截图**：支持手动滚动或平滑自动滚动（`G`）、横向长截图（`H`）、回滚自动去重、带 1:1 裁切放大镜的实时预览（按住 `Shift` 做 1px 精调）、自动裁剪（`A`）与去纯色边，完成后可直接复制、贴图、保存、标注或识字。
- **原生区域录屏**：调用 Windows Media Foundation 输出 **H.264 MP4**，并原生编码 **GIF** 与 **动图 WebP**，不依赖外部 FFmpeg。支持 15 / 24 / 30 / 60 FPS，质量/均衡/体积三档，流式写盘不设录制时长上限；支持 WASAPI 系统内录与麦克风双路混音（0%–200% 独立增益步进）、鼠标轨迹平滑与点击波纹、按键提示 HUD，以及录后首尾裁剪和倍速导出。
- **步骤记录**：记录每次鼠标点击并截取窗口画面，导出 Markdown、PDF 或拼接长图贴到桌面。

### 离线 OCR、可选云端 AI 与本机 CLI / MCP 服务
- **离线 PP-OCRv5 与纯本地扫码**：文字识别基于 `rapidocr-core` 运行在独立子进程 `loupe.exe --ocr-worker` 中（优先 DirectML 显卡推理，不支持时回退 CPU，闲置 60 秒自动退出以完全归还显存/驱动内存；子进程不可用时仅文字 OCR 支持主进程 CPU 后备），二维码（`rqrr`）与一维条码（自研纯 Rust 解码器）则直接在进程内解码。支持在截图覆盖层与贴图上直接拖选文字，按智能排版、保留原样、Markdown 或 TSV 表格复制，并支持无损荧光笔、波浪线、下划线与删除线标记。
- **可选云端翻译与识字（默认关闭）**：仅在用户于「设置 -> 模型」（或 `config.toml`）填写接口与密钥并主动点击时联网，支持文本翻译、看图直译、云端 OCR（视觉模型或 Mistral OCR）、公式识别（LaTeX / Word OMML）与文档转 Markdown。兼容 OpenAI Chat Completions、OpenAI Responses、Gemini、Claude 与 Mistral OCR，支持导入纯声明式 JSON 协议/清理模板。写入 `config.toml` 的密钥自动经 Windows **DPAPI**（`dpapi:v1:`）按当前用户加密，导出配置时自动剥离密钥。
- **本机 CLI 与 10 工具 MCP 服务**：纯本机命名管道 `\\.\pipe\loupe-agent`（4 并发实例）与 stdio MCP 服务（`loupe mcp`，支持 `2026-07-28` 与 `2025-11-25` 协议）。
  - CLI 子命令：`capture`、`ocr`、`windows`、`ui-tree`、`select`、`pin`、`steps start --wait`、`history`、`point`、`doctor`、`mcp`。
  - 10 个 MCP 工具：`capture_screen`、`capture_window`、`list_windows`、`ocr_image`、`read_ui_tree`、`ask_user_to_select`、`pin_image`、`record_user_steps`、`search_history`、`point_at`。

<div align="center">
<table>
  <tr>
    <td><img src="docs/images/ocr-bar-dark.png" alt="Loupe 离线 OCR 操作条" width="420"></td>
    <td><img src="docs/images/history-search-dark.png" alt="Loupe 本地截图历史搜索" width="420"></td>
  </tr>
  <tr>
    <td align="center">离线 OCR 操作条与导出菜单</td>
    <td align="center">本地截图历史全文搜索</td>
  </tr>
</table>
</div>

## 快捷键速查

### 全局热键（可在「设置 -> 快捷键」自定义）

| 快捷键 | 功能 |
| --- | --- |
| `Ctrl+1` | 开始截图 |
| `Ctrl+2` | 贴图（剪贴板内容，或在覆盖层内贴选区） |
| `Ctrl+Shift+2` | 显示 / 隐藏全部贴图 |
| `Ctrl+3` | 恢复最近关闭的贴图 |
| `Alt+1` | 自定义截图 |
| `Alt+W` | 窗口实时贴图 |
| `` Alt+` `` | 将资源管理器选中文件/文件夹贴成卡片 |
| `Ctrl+Alt+R` | 开始区域录屏 |
| `Ctrl+Alt+T` | 切换当前前景窗口置顶 |
| `Win + 左键 / 中键 / 右键拖动` | 全局快截：贴图 / 复制图片 / 复制识别文字 |

### 截图覆盖层

| 快捷键 | 功能 |
| --- | --- |
| `Q` | 循环切换选区模式（矩形 / 套索 / 多边形 / 多窗口） |
| `F` / `Ctrl+A` | 选当前显示器全屏（连按两次 `Ctrl+A` 选全部虚拟屏） |
| `R` / `Shift+R` | 复用上次选区 / 循环最近 20 条历史选区 |
| `Tab` | 切换 UIA 控件吸附（未框选时）/ 矩形与椭圆互切 / 直线形态 / 折线末端箭头 |
| `W` `A` `S` `D` 或方向键 | 光标 1px 微调（未框选时） |
| 方向键 / `Ctrl+方向键` / `Shift+方向键` | 移动选区 1px / 对应边外扩 1px / 对应边内缩 1px |
| `C` / `Shift` / `Alt+C` | 复制取色值 / 切换 HEX 与 RGB / 复制光标坐标 |
| `1`–`9`、`0`、`V`、`E` | 矩形(`1`)、椭圆(`2`)、直线(`3`)、箭头(`4`)、手绘(`5`)、荧光笔(`6`)、模糊(`7`)、文本(`8`)、序号(`9`)、聚光灯(`0`)、移动(`V`)、橡皮擦(`E`) |
| `M` | 循环切换 7 种模糊与擦除模式（模糊工具或选中模糊对象时） |
| `Z` / `X` / `Shift+B` | 序号加一 / 减一 / 循环切换 5 种徽标外观样式 |
| `Shift+W` / `Alt+W` | 开关置顶水印 / 编辑水印文字 |
| `B` / `[` `]` | 开关导出美化圆角阴影 / 增减圆角半径 |
| `G` / `P` / `` ` `` | 三分法网格 / 相对选区坐标 / 开关捕获到的鼠标指针 |
| `,` / `.` | 向前回看 / 向后前进本地截图历史 |
| `Ctrl+Z` / `Ctrl+Y`（`Ctrl+Shift+Z`）/ `Ctrl+Shift+Del` | 撤销 / 重做 / 清空全部标注 |
| `L` | 进入滚动长截图 |
| `O` / `Shift+C` | 对当前选区执行离线 OCR |
| `Shift+Q` / `Shift+E` | 快捷表格识别（TSV）/ 文档结构识别（Markdown） |
| `Enter` / `Ctrl+C` | 复制图片并完成 |
| `Ctrl+2` / `Ctrl+T` | 将选区贴到桌面 |
| `Ctrl+S` / `Ctrl+Shift+S` | 另存为 / 快速保存 |
| `Ctrl+Shift+C` | 复制为 Markdown Base64 图片 |
| `Ctrl+Shift+1` | 再次截图（截取 Loupe 自身覆盖层界面） |
| `Ctrl+Enter` / `Ctrl+Shift+Enter` / `Backspace` | 连续多处复制 / 加入纵向拼图 / 撤回上一段拼图 |
| `Ctrl+G` | 手动输入精确像素宽高 |
| `Ctrl+R` | 按同一窗口重复上一张矩形截图 |
| `Ctrl+Shift+P` | 开启本次私密截图（不入历史、禁用云端功能） |
| `F5` | 刷新底层屏幕画面（保留当前选区与标注） |
| `Esc` / `Ctrl+W` | 取消 / 退出覆盖层 |

### 贴图窗口

| 快捷键 | 功能 |
| --- | --- |
| `1` / `2`（支持小键盘） | 顺时针 / 逆时针旋转 90° |
| `3` / `4`（支持小键盘） | 水平翻转 / 垂直翻转 |
| `5` / `6`（支持小键盘） | 切换灰度 / 反色 |
| `7` / `8`（支持小键盘） | 调高 / 调低亮度 |
| `0`（支持小键盘） | 一键重置变换、滤镜、缩放与透明度 |
| `R` / `M` / 双击 | 折叠为缩略图 / 展开 |
| `H` | 显示 / 隐藏贴图上的标注 |
| `T` / `Ctrl+T` | 切换窗口置顶 / 鼠标点击穿透 |
| `L` | 锁定 / 解锁贴图（防误关与误移） |
| `Y` | 切换贴图边框与阴影 |
| `B` / `V` | 隐藏当前贴图 / 隐藏其余全部贴图 |
| `P` | 暂停 / 继续播放 GIF 或动图 WebP |
| `F5` | 原位复拍并对比前后画面 |
| `Space` | 重新编辑该贴图的标注 |
| `O`（`Ctrl+O`）/ `E` | 交互式 OCR 选字 / 切换 OCR 浮层 |
| `Shift+C` / `Shift+Q` / `Shift+E` / `Shift+D` | 复制识别全文 / 表格 TSV / 文档 Markdown / 解码二维码与条码 |
| `Alt+C` | 吸取光标处色值 |
| `Ctrl+C` / `Ctrl+V` | 复制图片（或文本/文件路径）/ 从剪贴板替换贴图 |
| `Ctrl+S` / `Ctrl+Shift+S` | 另存为 / 快速保存 |
| `=`（`+`）/ `-` / 滚轮 | 放大 / 缩小（`Shift+滚轮` 做 1% 精细缩放） |
| `[` / `]` / `Ctrl+滚轮` | 降低 / 提高透明度 |
| `Tab` / `Shift+Tab` | 切换到下一张 / 上一张贴图 |
| `Esc` / `Ctrl+W` | 关闭贴图（可在设置中开启按两次 `Esc` 确认） |
| `Shift+Esc` / `Ctrl+D` | 彻底销毁贴图（不留入恢复历史） |

### 滚动长截图

| 快捷键 | 功能 |
| --- | --- |
| `G` | 开启 / 暂停平滑自动滚动 |
| `H` | 切换横向长截图 |
| `A` | 开关自动裁剪 |
| `K` / `J`（`Shift+K` / `Shift+J`、`R`） | 裁剪顶部 / 底部边缘（`Shift` 撤销裁剪，`R` 重置） |
| `M` | 调整截屏区域 |
| `E` / `Shift+C` | 进入标注编辑 / 离线 OCR 识别 |
| `Enter` / `Ctrl+2`（`Ctrl+T`）/ `Ctrl+Shift+S` | 复制 / 贴图 / 快速保存 |
| `Esc` / `Ctrl+W` | 取消 |

## 下载与快速上手

1. 前往 [GitHub Releases](https://github.com/TheWiseWolfHolo/Loupe/releases) 下载最新版本：
   - **`loupe-v<version>-x86_64-windows.exe`**：单文件可执行程序（静态 CRT，无需额外运行库）。
   - **`loupe-v<version>-x86_64-portable.zip`**：绿色便携压缩包，内置空文件 `portable.flag`（数据存放在 `.\data\`）、许可声明及 `scripts/install-models.ps1`。
2. **Windows SmartScreen 提示说明**：开源版本未购买商业 Authenticode 签名证书，首次运行可能弹出「Windows 已保护你的电脑」。建议先用 `SHA256SUMS.txt` 校验文件哈希（或自行从源码编译），确认无误后点击「更多信息 -> 仍要运行」。
3. **按需安装离线 OCR 与 MI-GAN 模型**：发行包不包含第三方模型权重和微软专有组件 `DirectML.dll`。需要离线识字或离线 AI 擦除时，运行带 SHA-256 校验的安装脚本：

```powershell
# 下载 PP-OCRv5 模型、ONNX Runtime 与 DirectML 到 %APPDATA%\loupe\models
pwsh -File scripts/install-models.ps1

# 额外下载可选的 MI-GAN 离线 AI 擦除模型（约 27 MB）
pwsh -File scripts/install-models.ps1 -WithInpaint

# 便携模式：安装到 loupe.exe 同级的 .\data\models
pwsh -File scripts/install-models.ps1 -ModelsDir .\data\models
```

4. **便携模式**：在 `loupe.exe` 同目录放置空文件 `portable.flag`，配置文件、贴图会话、历史记录和模型均保存在 `<exe_dir>\data\`，不再写入 `%APPDATA%\loupe\`。

## 从源码构建

需要 Windows 10/11 x64、Rust stable（2024 edition）与 MSVC C++ Build Tools。

```powershell
# 编译发布版（静态链接 MSVC CRT）
cargo build --release

# 运行代码格式、Clippy 与无头单测
pwsh -File scripts/check.ps1

# 检查依赖许可与安全公告
cargo deny check

# 安装到当前用户目录 %LOCALAPPDATA%\Programs\Loupe（无需管理员权限）
pwsh -File scripts/install-local.ps1
```

### 双签更新与自定义更新源

软件内更新检查默认关闭，默认清单指向 GitHub Releases 的 `latest.json`。更新清单必须同时通过 **Ed25519** 与 **FIPS 204 ML-DSA-65** 两把公钥验签，安装包校验 SHA-256 后再原子替换。二次发行版可在编译期通过环境变量 `LOUPE_UPDATE_MANIFEST_URL`（使用标准 HTTPS 443 端口）、`LOUPE_UPDATE_ED25519_PUBKEY` 和 `LOUPE_UPDATE_MLDSA65_PUBKEY` 替换更新源与内置公钥，并通过 `cargo run --example update-keygen -- --out <仓库外目录>` 与 `update-sign` 生成密钥和双签清单。

## 相关文档

- [架构说明](docs/ARCHITECTURE.md)：线程模型、坐标系、HDR 采集与进程间通信
- [决策记录](docs/DECISIONS.md)：关键技术取舍
- [贡献指南](CONTRIBUTING.md)：环境准备、编码约束与 PR 清单
- [安全策略](SECURITY.md)：本地优先安全模型与漏洞私密上报渠道
- [第三方组件声明](THIRD-PARTY.md)：Rust 依赖许可、Phosphor 图标与按需下载组件

## 许可证与上游致谢

Loupe 采用 **GNU General Public License v3.0 only (`GPL-3.0-only`)** 开源，详见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

Loupe 源自 [AirSnip（轻截）](https://github.com/bd-dxg/airsnip)（`GPL-3.0-only`），保留上游 AirSnip Git 历史并独立维护开发。
