# 工具索引

| 用途 | 入口 |
| --- | --- |
| 构建 Vita 版 | [build-vita.ps1](build-vita.ps1)、[构建说明](../docs/VITA.md) |
| 使用已验证模板打包 | [package-vita.py](package-vita.py) |
| 核对 Vita FFmpeg 绑定 | [check-vita-ffmpeg-abi.ps1](check-vita-ffmpeg-abi.ps1)，由构建脚本调用 |
| 拆分大型 GPK | [split-gpk.py](split-gpk.py) |
| 生成启动器资源和字体 | [assets/](assets/README.md) |
| 播放、音频与性能验证 | [vita-perf-check](vita-perf-check/README.md) |
| Cross Days 菜单检查 | [cross-ui-check](cross-ui-check/Cargo.toml) |
| 存档提示与 UI 回归 | [save-prompt-check](save-prompt-check/Cargo.toml)、[ui-regression](ui-regression/Cargo.toml) |

Cross Days 本地安装所需的文件工具和使用条件见[文件工具说明](../docs/TOOLS.md)。
