# 生成 THIRD-PARTY.md（第三方组件声明）
# 用法：pwsh -File scripts/gen-third-party.ps1（需 PowerShell 7；Windows PowerShell 5.1 会把无 BOM 的中文读成乱码）
# 依赖变更后重跑。许可证白名单位于仓库根目录的 deny.toml。
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$metadata = & cargo metadata --format-version 1 --locked
if ($LASTEXITCODE -ne 0) { throw "cargo metadata 失败，退出码 $LASTEXITCODE" }
$pkgs = ($metadata | ConvertFrom-Json).packages |
    Where-Object { $_.source -ne $null } |
    Sort-Object name, version

$sb = [System.Text.StringBuilder]::new()
[void]$sb.AppendLine("# 第三方组件声明")
[void]$sb.AppendLine()
[void]$sb.AppendLine("Loupe 使用 **GPL-3.0-only**。Cargo 锁定的第三方依赖共 $($pkgs.Count) 个 crate，包含各平台、运行期、构建期和开发期依赖。")
[void]$sb.AppendLine()
[void]$sb.AppendLine("许可证表达式来自各 crate 的元数据，保留原有的许可证选项和例外条款。")
[void]$sb.AppendLine()
[void]$sb.AppendLine("发布前运行 ``cargo deny check``。检查配置位于仓库根目录的 ``deny.toml``。")
[void]$sb.AppendLine()
[void]$sb.AppendLine("## 按许可证分组")
[void]$sb.AppendLine()
foreach ($g in ($pkgs | Group-Object license | Sort-Object Name)) {
    [void]$sb.AppendLine("### $($g.Name)")
    [void]$sb.AppendLine()
    foreach ($p in $g.Group) { [void]$sb.AppendLine("- $($p.name) $($p.version)") }
    [void]$sb.AppendLine()
}
[void]$sb.AppendLine("## 许可证全文")
[void]$sb.AppendLine()
foreach ($lic in @(
        @("MIT", "https://opensource.org/license/mit"),
        @("Apache-2.0", "https://www.apache.org/licenses/LICENSE-2.0"),
        @("BSD-3-Clause", "https://opensource.org/license/bsd-3-clause"),
        @("BSD-2-Clause", "https://opensource.org/license/bsd-2-clause"),
        @("BSD-1-Clause", "https://spdx.org/licenses/BSD-1-Clause.html"),
        @("CC0-1.0", "https://creativecommons.org/publicdomain/zero/1.0/legalcode"),
        @("LGPL-2.1-or-later", "https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html"),
        @("LLVM-exception", "https://spdx.org/licenses/LLVM-exception.html"),
        @("NCSA", "https://spdx.org/licenses/NCSA.html"),
        @("Zlib", "https://opensource.org/license/zlib"),
        @("0BSD", "https://opensource.org/license/0bsd"),
        @("Unlicense", "https://unlicense.org/"),
        @("Unicode-3.0", "https://www.unicode.org/license.txt"),
        @("IJG", "https://www.ijg.org/"),
        @("ISC", "https://opensource.org/license/isc-license-txt")
    )) {
    [void]$sb.AppendLine("- $($lic[0]): $($lic[1])")
}

[void]$sb.AppendLine("## 图标与美术资源")
[void]$sb.AppendLine()
[void]$sb.AppendLine('界面图标位于 `assets/icons/ui/`，来源和绘制规范见 [图标说明](assets/icons/ui/README.md)。')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### Phosphor Icons（MIT）")
[void]$sb.AppendLine()
[void]$sb.AppendLine("- 来源：https://github.com/phosphor-icons/react（``@phosphor-icons/react`` 2.1.10，`duotone` 权重）")
[void]$sb.AppendLine("- 许可证：MIT，https://github.com/phosphor-icons/react/blob/v2.1.10/LICENSE")
[void]$sb.AppendLine('- 使用范围：`assets/icons/ui/` 下全部 93 枚双层光学界面图标，对应关系见 `scripts/import-phosphor.py`。')
[void]$sb.AppendLine()
[void]$sb.AppendLine('```text')
[void]$sb.AppendLine('MIT License')
[void]$sb.AppendLine()
[void]$sb.AppendLine('Copyright (c) 2020 Phosphor Icons')
[void]$sb.AppendLine()
[void]$sb.AppendLine('Permission is hereby granted, free of charge, to any person obtaining a copy')
[void]$sb.AppendLine('of this software and associated documentation files (the "Software"), to deal')
[void]$sb.AppendLine('in the Software without restriction, including without limitation the rights')
[void]$sb.AppendLine('to use, copy, modify, merge, publish, distribute, sublicense, and/or sell')
[void]$sb.AppendLine('copies of the Software, and to permit persons to whom the Software is')
[void]$sb.AppendLine('furnished to do so, subject to the following conditions:')
[void]$sb.AppendLine()
[void]$sb.AppendLine('The above copyright notice and this permission notice shall be included in all')
[void]$sb.AppendLine('copies or substantial portions of the Software.')
[void]$sb.AppendLine()
[void]$sb.AppendLine('THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR')
[void]$sb.AppendLine('IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,')
[void]$sb.AppendLine('FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE')
[void]$sb.AppendLine('AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER')
[void]$sb.AppendLine('LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,')
[void]$sb.AppendLine('OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE')
[void]$sb.AppendLine('SOFTWARE.')
[void]$sb.AppendLine('```')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### 本项目应用图标")
[void]$sb.AppendLine()
[void]$sb.AppendLine("- 范围：``assets/icons/app.ico`` 与 ``assets/icons/logo-512.png``。")
[void]$sb.AppendLine("- 许可：与项目本体一致，GPL-3.0-only。")
[void]$sb.AppendLine()
[void]$sb.AppendLine("## 可选离线推理模型与运行时（按需下载）")
[void]$sb.AppendLine()
[void]$sb.AppendLine('以下组件不包含在 Loupe 源码树和官方发行包中，仅在用户主动运行 `scripts/install-models.ps1` 或在设置面板中点击下载时由用户本机按需获取，并按 `models.lock.json` 或代码内置 SHA-256 校验：')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### RapidOCR / PP-OCRv5 模型（Apache-2.0）")
[void]$sb.AppendLine()
[void]$sb.AppendLine('- 来源：https://github.com/RapidAI/RapidOCR 与 https://github.com/PaddlePaddle/PaddleOCR（固定版本 `v3.9.0`，见 `models.lock.json`）')
[void]$sb.AppendLine("- 许可证：Apache-2.0，https://www.apache.org/licenses/LICENSE-2.0")
[void]$sb.AppendLine('- 文件：`ch_PP-OCRv5_det_mobile.onnx`、`ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx`、`ch_PP-OCRv5_rec_mobile.onnx`、`ppocrv5_dict.txt`')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### MI-GAN 离线图像修补模型（MIT）")
[void]$sb.AppendLine()
[void]$sb.AppendLine("- 来源：https://huggingface.co/andraniksargsyan/migan（上游项目 https://github.com/Picsart-AI-Research/MI-GAN）")
[void]$sb.AppendLine("- 许可证：MIT，https://opensource.org/license/mit")
[void]$sb.AppendLine('- 文件：`migan_pipeline_v2.onnx`（可选，仅启用离线 AI 智能擦除时按需下载）')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### ONNX Runtime（MIT）")
[void]$sb.AppendLine()
[void]$sb.AppendLine('- 来源：https://github.com/microsoft/onnxruntime（NuGet 包 `Microsoft.ML.OnnxRuntime.DirectML` `1.24.4`，见 `models.lock.json`）')
[void]$sb.AppendLine("- 许可证：MIT，https://github.com/microsoft/onnxruntime/blob/main/LICENSE")
[void]$sb.AppendLine('- 文件：`onnxruntime.dll`（动态按需加载于 `--ocr-worker` 子进程）')
[void]$sb.AppendLine()
[void]$sb.AppendLine("### DirectML（Microsoft Redistributable，非 GPL 组件）")
[void]$sb.AppendLine()
[void]$sb.AppendLine('- 来源：NuGet 包 `Microsoft.AI.DirectML` `1.15.4`（见 `models.lock.json`）')
[void]$sb.AppendLine("- 许可证：Microsoft 专有可再分发许可条款（见 NuGet 包内许可文件）")
[void]$sb.AppendLine('- 说明：Loupe 源码仓库、便携包与安装程序均不打包、不再分发 `DirectML.dll`。用户如希望启用本地 GPU 加速推理，可通过 `scripts/install-models.ps1` 自行从 Microsoft 官方 NuGet 源按需下载；未安装时 Loupe 自动使用 CPU 推理或纯本地算法。')
[void]$sb.AppendLine()

$out = Join-Path $root "THIRD-PARTY.md"
# 统一为 LF（.gitattributes 要求），去尾部多余空行
$text = (($sb.ToString() -replace "`r`n", "`n").TrimEnd("`n") + "`n")
[System.IO.File]::WriteAllText($out, $text, [System.Text.UTF8Encoding]::new($false))
Write-Host "[loupe] 已写入 $out（$($pkgs.Count) 个 crate）"
