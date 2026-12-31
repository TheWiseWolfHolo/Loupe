# 界面图标

工具栏、状态条、菜单和设置面板共用的双层光学图标（Phosphor Duotone，MIT 许可）。运行时由 `src/render/icon/` 解析成 `LayerRole::Tone`（半透明玻璃内填层）与 `LayerRole::Primary`（精密轮廓层）两层路径，并按 `IconState::{Rest, Hover, Active, Monochrome}` 动态调节内填层通透度。

## 规格

- 统一 `viewBox="0 0 24 24"` 网格，只含 `<path>`，颜色只用 `currentColor`。
- Tone 层标注 `opacity="0.2" data-layer="tone"`，在液态玻璃表面上静息呈现轻透玻璃内腔，悬停与选中态随透镜抬升而充盈。
- `render::icon` 单元测试会校验全部图标解析、留白越界、平衡墨量与透明度区间。

## 来源与更新

- 全部 93 枚图标由 `scripts/import-phosphor.py` 从官方 `@phosphor-icons/react`（MIT 许可，作者 Helena Zhang & Tobias Fried）的 `duotone` 权重规范化生成，禁止手写粗糙路径。
- 更新步骤：
  1. 修改 `scripts/import-phosphor.py` 中的 `PHOSPHOR` 对照表。
  2. 运行 `python scripts/import-phosphor.py`。
  3. 新增图标时同步登记到 `src/render/icon/data.rs`。
  4. 运行 `cargo test render::icon` 校验全部几何与视觉墨量约束。
