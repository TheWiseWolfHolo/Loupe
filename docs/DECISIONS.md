# Loupe 决策记录

## D-001 普通权限与当前用户自启

程序以 `asInvoker` 启动，权限由启动方决定。用户启用自启时只写当前用户的 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`。高完整性进程的部分窗口操作受 Windows UIPI 限制。

## D-002 本地 OCR 与动态 ONNX Runtime

OCR 使用 `rapidocr-core` 的 `load-dynamic` 和 `directml` feature，在本机读取 PP-OCR 模型。ONNX Runtime 作为 DLL 按需加载，推理放在按需启动的子进程 `loupe.exe --ocr-worker` 里，优先用 DirectML，会话初始化不支持 DirectML 时使用 CPU。显卡推理会让驱动在进程内占用约 2 GB 私有内存，释放会话后仍剩约 290 MB，只有进程退出才能全部归还，所以子进程闲置 60 秒后自行退出，主进程不启用 DirectML。子进程起不来时主进程用不带内存池的 CPU 推理作后备（约 55 MB，闲置 2 分钟后释放）。检测前不再把短边放大到 736，整图上限为 4096，两项均按实测的速度和准确率确定。覆盖层显示首帧后再预热子进程。模型与 DLL 单独安装并按 `models.lock.json` 校验。

## D-003 GitHub Releases 更新源与双签校验

更新清单默认指向 `https://github.com/TheWiseWolfHolo/Loupe/releases/latest/download/latest.json`，发行维护者也可在编译期通过 `LOUPE_UPDATE_MANIFEST_URL`、`LOUPE_UPDATE_ED25519_PUBKEY` 和 `LOUPE_UPDATE_MLDSA65_PUBKEY` 环境变量覆盖清单地址与公钥。客户端读取版本、SHA-256、Ed25519 签名和 FIPS 204 ML-DSA-65 签名，两把签名同时验签通过后才下载并校验安装包。更新检查默认关闭，仅在用户手动触发或主动开启启动时检查后联网。密钥生成与清单双签由 `examples/update-keygen.rs`、`examples/update-sign.rs` 以及 GitHub Actions 发布流程负责。

## D-004 保留来源，独立维护

Loupe 保留上游 AirSnip Git 历史和 GPL-3.0-only 许可，维护自己的仓库、配置和文档。后续独立开发，停止合并上游。

## D-005 截图与识别数据留在本机

截图、OCR、隐私打码和诊断过程都在本机完成。翻译是例外：用户在 `[translate]` 里配置了模型后，点「翻译」时把识别出的文字发给该接口；点「公式」或「文档」时发送选区图片。都不自动触发。长截图故障帧可能含屏幕内容，只在本机诊断。联网功能默认关闭，由用户主动触发或开启。

## D-006 常驻与响应预算

待机 CPU 目标 0%，OCR 卸载后的待机私有工作集目标不超过 25 MB。1080p 热键到覆盖层显示不超过 150 ms，交互目标 60 FPS，Release exe 不超过 6 MB。待机线程使用阻塞等待，定时任务只在需要时设置一次性定时器。性能测试记录采样环境和实测数值。

## D-007 截图历史只存遮盖后的整屏

历史保留整屏，回看旧图后还能重新框选。用户在选区里加的马赛克、模糊、纯色遮盖和智能擦除在入库前烘进整屏底图，箭头、文字等其余标注不烘入。回看旧图期间入库的是进入回看前的现场，标注画在旧图上，不套用到它。选区外的画面仍会进历史，不想留就把历史张数设为 0。

## D-008 Agent 管道多实例

`\\.\pipe\loupe-agent` 开 4 个实例，各有一个服务线程，请求进同一个队列，主线程每条消息取一个。步骤记录会占着一个连接直到用户停止，其余实例继续接待识字、历史查询和屏幕指示。截图覆盖层同一时间只有一个，冲突由主线程返回 `Busy`。历史查询也经管道交给常驻进程，索引只有一个进程读写。
