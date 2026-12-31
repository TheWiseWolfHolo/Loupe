# 第三方组件声明

Loupe 使用 **GPL-3.0-only**。Cargo 锁定的第三方依赖共 239 个 crate，包含各平台、运行期、构建期和开发期依赖。

许可证表达式来自各 crate 的元数据，保留原有的许可证选项和例外条款。

发布前运行 `cargo deny check`。检查配置位于仓库根目录的 `deny.toml`。

## 按许可证分组

### (MIT OR Apache-2.0) AND IJG

- jpeg-encoder 0.7.1

### (MIT OR Apache-2.0) AND ISC

- rqrr 0.11.0

### (MIT OR Apache-2.0) AND NCSA

- libfuzzer-sys 0.4.13

### (MIT OR Apache-2.0) AND Unicode-3.0

- unicode-ident 1.0.26

### 0BSD OR MIT OR Apache-2.0

- adler2 2.0.1

### Apache-2.0

- ab_glyph 0.2.33
- ab_glyph_rasterizer 0.1.10
- approx 0.5.1
- owned_ttf_parser 0.25.3
- rapidocr-core 0.3.1
- simba 0.8.1

### Apache-2.0 OR MIT

- autocfg 1.5.1
- ed25519 3.0.0
- equivalent 1.0.2
- indexmap 2.14.2
- keccak 0.1.6
- no_std_io2 0.9.4
- pin-project-lite 0.2.19
- portable-atomic 1.15.0
- portable-atomic-util 0.2.8
- signature 3.0.0
- zeroize 1.9.1
- zeroize_derive 1.5.0

### Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT

- wasi 0.11.1+wasi-snapshot-preview1
- wasip2 1.0.4+wasi-0.2.12
- wit-bindgen 0.57.1

### BSD-2-Clause

- arrayref 0.3.9
- av1-grain 0.2.5
- rav1e 0.8.1
- v_frame 0.3.9

### BSD-2-Clause OR Apache-2.0 OR MIT

- zerocopy 0.8.64
- zerocopy-derive 0.8.64

### BSD-3-Clause

- avif-serialize 0.8.9
- curve25519-dalek 5.1.0
- ed25519-dalek 3.0.0
- exr 1.74.3
- lebe 0.5.3
- nalgebra 0.32.6
- ravif 0.13.0
- subtle 2.6.1
- tiny-skia 0.12.0
- tiny-skia-path 0.12.0

### BSD-3-Clause OR Apache-2.0

- moxcms 0.8.1
- pxfm 0.1.30

### CC0-1.0 OR Apache-2.0

- imgref 1.12.3

### ISC

- libloading 0.9.1

### MIT

- aligned-vec 0.6.4
- arg_enum_proc_macro 0.3.4
- av-scenechange 0.14.1
- built 0.8.1
- color_quant 1.1.0
- crunchy 0.2.4
- embed-resource 3.0.11
- equator 0.4.2
- equator-macro 0.4.2
- fax 0.2.7
- generic-array 0.14.7
- imageproc 0.25.1
- interpolate_name 0.2.4
- libm 0.2.16
- loop9 0.1.5
- lru 0.18.5
- maybe-rayon 0.1.1
- new_debug_unreachable 1.0.6
- nom 8.0.0
- noop_proc_macro 0.3.0
- rgb 0.8.53
- simd_helpers 0.1.0
- simd-adler32 0.3.10
- slab 0.4.12
- strict-num 0.1.1
- tiff 0.11.3
- tracing 0.1.44
- tracing-core 0.1.36
- vswhom 0.1.0
- vswhom-sys 0.1.3
- winnow 0.7.15
- winnow 1.0.4
- winreg 0.55.0
- y4m 0.8.0
- zmij 1.0.23

### MIT OR Apache-2.0

- aligned 0.4.3
- anyhow 1.0.104
- arbitrary 1.5.0
- arrayvec 0.7.8
- as-slice 0.2.1
- bit_field 0.10.4
- bitflags 2.13.2
- block-buffer 0.10.4
- block-buffer 0.12.2
- bumpalo 3.20.4
- cc 1.6.0
- cfg-if 1.0.5
- cpufeatures 0.2.17
- cpufeatures 0.3.2
- crc32fast 1.5.2
- crossbeam-deque 0.8.8
- crossbeam-epoch 0.9.21
- crossbeam-utils 0.8.23
- crypto-common 0.1.7
- crypto-common 0.2.2
- digest 0.10.7
- digest 0.11.3
- either 1.19.0
- fdeflate 0.3.7
- find-msvc-tools 0.1.14
- fips204 0.5.2
- flate2 1.1.10
- futures-core 0.3.34
- futures-task 0.3.34
- futures-util 0.3.34
- getrandom 0.2.17
- getrandom 0.3.4
- getrandom 0.4.3
- gif 0.14.2
- half 2.7.1
- hashbrown 0.17.1
- hybrid-array 0.4.16
- image 0.25.10
- image-webp 0.2.4
- itertools 0.12.1
- itertools 0.14.0
- itoa 1.0.18
- jobserver 0.1.35
- js-sys 0.3.107
- libc 0.2.190
- log 0.4.34
- multiversion 0.8.1
- multiversion-macros 0.8.1
- ndarray 0.17.2
- num 0.4.3
- num-bigint 0.4.8
- num-complex 0.4.6
- num-derive 0.4.2
- num-integer 0.1.47
- num-iter 0.1.46
- num-rational 0.4.2
- num-traits 0.2.19
- once_cell 1.21.4
- ort 2.0.0-rc.15
- ort-sys 2.0.0-rc.15
- paste 1.0.15
- pastey 0.1.1
- png 0.18.1
- ppv-lite86 0.2.21
- proc-macro2 1.0.107
- profiling 1.0.18
- profiling-procmacros 1.0.18
- quote 1.0.47
- rand 0.8.8
- rand 0.9.5
- rand_chacha 0.3.1
- rand_chacha 0.9.0
- rand_core 0.6.4
- rand_core 0.9.5
- rand_distr 0.4.3
- rayon 1.12.0
- rayon-core 1.13.0
- rustc_version 0.4.1
- rustversion 1.0.23
- semver 1.0.28
- serde 1.0.230
- serde_core 1.0.230
- serde_derive 1.0.230
- serde_json 1.0.157
- serde_spanned 0.6.9
- serde_spanned 1.1.1
- sha2 0.10.9
- sha2 0.11.3
- sha3 0.10.9
- shlex 2.0.1
- smallvec 1.16.6
- stable_deref_trait 1.2.1
- syn 2.0.119
- syn 3.0.6
- target-features 0.1.6
- thiserror 2.0.21
- thiserror-impl 2.0.21
- toml 0.8.23
- toml 1.1.6+spec-1.1.0
- toml_datetime 0.6.11
- toml_datetime 1.1.1+spec-1.1.0
- toml_edit 0.22.27
- toml_parser 1.1.3+spec-1.1.0
- toml_write 0.1.2
- toml_writer 1.1.2+spec-1.1.0
- ttf-parser 0.25.1
- typenum 1.20.1
- wasm-bindgen 0.2.130
- wasm-bindgen-macro 0.2.130
- wasm-bindgen-macro-support 0.2.130
- wasm-bindgen-shared 0.2.130
- weezl 0.1.12
- windows 0.62.2
- windows_aarch64_gnullvm 0.52.6
- windows_aarch64_msvc 0.52.6
- windows_i686_gnu 0.52.6
- windows_i686_gnullvm 0.52.6
- windows_i686_msvc 0.52.6
- windows_x86_64_gnu 0.52.6
- windows_x86_64_gnullvm 0.52.6
- windows_x86_64_msvc 0.52.6
- windows-collections 0.3.2
- windows-core 0.62.2
- windows-future 0.3.2
- windows-implement 0.60.2
- windows-interface 0.59.3
- windows-link 0.2.1
- windows-numerics 0.3.1
- windows-result 0.4.1
- windows-strings 0.5.1
- windows-sys 0.59.0
- windows-targets 0.52.6
- windows-threading 0.2.1

### MIT OR Apache-2.0 OR BSD-1-Clause

- fiat-crypto 0.3.0

### MIT OR Apache-2.0 OR LGPL-2.1-or-later

- r-efi 5.3.0
- r-efi 6.0.0

### MIT OR Apache-2.0 OR Zlib

- zune-core 0.5.3
- zune-inflate 0.2.54
- zune-jpeg 0.5.15

### MIT OR Zlib OR Apache-2.0

- miniz_oxide 0.8.9
- miniz_oxide 0.9.1

### MIT/Apache-2.0

- bitstream-io 4.10.0
- curve25519-dalek-derive 0.1.1
- g2gen 1.2.2
- g2p 1.2.2
- g2poly 1.2.2
- matrixmultiply 0.3.11
- qoi 0.4.1
- quick-error 2.0.1
- rawpointer 0.2.1
- version_check 0.9.5

### Unlicense OR MIT

- byteorder-lite 0.1.0
- memchr 2.8.3

### Zlib

- foldhash 0.2.0
- zlib-rs 0.6.8

### Zlib OR Apache-2.0 OR MIT

- bytemuck 1.25.2
- safe_arch 0.7.4
- wide 0.7.33

## 许可证全文

- MIT: https://opensource.org/license/mit
- Apache-2.0: https://www.apache.org/licenses/LICENSE-2.0
- BSD-3-Clause: https://opensource.org/license/bsd-3-clause
- BSD-2-Clause: https://opensource.org/license/bsd-2-clause
- BSD-1-Clause: https://spdx.org/licenses/BSD-1-Clause.html
- CC0-1.0: https://creativecommons.org/publicdomain/zero/1.0/legalcode
- LGPL-2.1-or-later: https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html
- LLVM-exception: https://spdx.org/licenses/LLVM-exception.html
- NCSA: https://spdx.org/licenses/NCSA.html
- Zlib: https://opensource.org/license/zlib
- 0BSD: https://opensource.org/license/0bsd
- Unlicense: https://unlicense.org/
- Unicode-3.0: https://www.unicode.org/license.txt
- IJG: https://www.ijg.org/
- ISC: https://opensource.org/license/isc-license-txt
## 图标与美术资源

界面图标位于 `assets/icons/ui/`，来源和绘制规范见 [图标说明](assets/icons/ui/README.md)。

### Phosphor Icons（MIT）

- 来源：https://github.com/phosphor-icons/react（`@phosphor-icons/react` 2.1.10，duotone 权重）
- 许可证：MIT，https://github.com/phosphor-icons/react/blob/v2.1.10/LICENSE
- 使用范围：`assets/icons/ui/` 下全部 93 枚双层光学界面图标，对应关系见 `scripts/import-phosphor.py`。

```text
MIT License

Copyright (c) 2020 Phosphor Icons

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### 本项目应用图标

- 范围：`assets/icons/app.ico` 与 `assets/icons/logo-512.png`。
- 许可：与项目本体一致，GPL-3.0-only。

## 可选离线推理模型与运行时（按需下载）

以下组件不包含在 Loupe 源码树和官方发行包中，仅在用户主动运行 `scripts/install-models.ps1` 或在设置面板中点击下载时由用户本机按需获取，并按 `models.lock.json` 或代码内置 SHA-256 校验：

### RapidOCR / PP-OCRv5 模型（Apache-2.0）

- 来源：https://github.com/RapidAI/RapidOCR 与 https://github.com/PaddlePaddle/PaddleOCR（固定版本 `v3.9.0`，见 `models.lock.json`）
- 许可证：Apache-2.0，https://www.apache.org/licenses/LICENSE-2.0
- 文件：`ch_PP-OCRv5_det_mobile.onnx`、`ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx`、`ch_PP-OCRv5_rec_mobile.onnx`、`ppocrv5_dict.txt`

### MI-GAN 离线图像修补模型（MIT）

- 来源：https://huggingface.co/andraniksargsyan/migan（上游项目 https://github.com/Picsart-AI-Research/MI-GAN）
- 许可证：MIT，https://opensource.org/license/mit
- 文件：`migan_pipeline_v2.onnx`（可选，仅启用离线 AI 智能擦除时按需下载）

### ONNX Runtime（MIT）

- 来源：https://github.com/microsoft/onnxruntime（NuGet 包 `Microsoft.ML.OnnxRuntime.DirectML` `1.24.4`，见 `models.lock.json`）
- 许可证：MIT，https://github.com/microsoft/onnxruntime/blob/main/LICENSE
- 文件：`onnxruntime.dll`（动态按需加载于 `--ocr-worker` 子进程）

### DirectML（Microsoft Redistributable，非 GPL 组件）

- 来源：NuGet 包 `Microsoft.AI.DirectML` `1.15.4`（见 `models.lock.json`）
- 许可证：Microsoft 专有可再分发许可条款（见 NuGet 包内许可文件）
- 说明：Loupe 源码仓库、便携包与安装程序均不打包、不再分发 `DirectML.dll`。用户如希望启用本地 GPU 加速推理，可通过 `scripts/install-models.ps1` 自行从 Microsoft 官方 NuGet 源按需下载；未安装时 Loupe 自动使用 CPU 推理或纯本地算法。
