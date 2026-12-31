# Loupe 架构

## Windows 进程与窗口线程

主线程拥有隐藏消息窗口、托盘、设置面板与贴图窗口。贴图会跨截图会话存活，因此在主线程创建和销毁。截图热键启动独立线程，在线程上抓屏、建立覆盖层并处理覆盖层消息。覆盖层将贴图像素和操作结果通过主窗口消息交给主线程，结束时退出自己的消息循环。UI Automation 查询放到工作线程，以免目标窗口响应缓慢时冻结截图操作。

两个应用清单均使用 `asInvoker` 和 Per-Monitor V2 DPI 感知。`.cargo/config.toml` 为 MSVC 配置 `+crt-static`，使发布的 exe 可在没有单独安装 Visual C++ 运行库的机器上启动。调试构建保留控制台，发布构建使用 Windows GUI 子系统。

OCR 推理在子进程里做。主进程用同一个 exe 加 `--ocr-worker <模型目录>` 拉起它，经标准输入输出的管道传 RGB 像素和 JSON 结果，取消请求走同一条管道。子进程闲置 60 秒或父进程退出时结束。

## 坐标、采集与渲染

屏幕、DWM 边框、UIA 矩形和选区统一用物理像素。虚拟屏幕可能有负坐标，传入位图局部坐标时减去对应画布原点。DPI 缩放用于字体、工具栏尺寸和命中区域等界面几何，截图像素按原比例处理。

SDR 屏幕用 GDI `BitBlt`。HDR 输出走 DXGI Desktop Duplication，读取 scRGB FP16 并按显示器的 SDR 白点做色调映射，得到 8 位 sRGB。混合多屏分别采集 HDR 和 SDR 区域，再拼接到虚拟屏幕的位置。连续抓取同一 HDR 区域时复用 DDA 会话，避免逐帧重建设备。

标注对象放在原始截图之上，编辑按脏矩形更新。`tiny-skia` 在 CPU 上绘制几何，DirectWrite 栅格化文本。导出与贴图用同一套对象绘制逻辑烘焙标注。

## 剪贴板与文本输入

复制图片时发布 PNG 和 `CF_DIB`。`CF_DIB` 使用正高度和自底向上的 BGRA 行顺序，确保目标应用读取兼容格式时方向正确。内部位图仍使用自顶向下的 RGBA。

覆盖层自绘文本编辑器处理 `WM_IME_STARTCOMPOSITION`、`WM_IME_COMPOSITION` 和 `WM_IME_ENDCOMPOSITION`。输入法组合串用于预览，`GCS_RESULTSTR` 提供提交文本。`CFS_CANDIDATEPOS` 把候选框锚定于当前光标，`CFS_POINT` 同步组合窗口的位置。传给 IME 的是窗口客户区坐标，换行、移动光标或开始新组合时同步位置。设置面板的保存模板输入框也用同样的候选框定位方式。
