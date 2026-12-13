# 仓库整理记录

此目录是可发布的独立 Git 工作树，从本地 DaysEngine 的上游提交 `87b90a0` 派生，保留上游历史。
未更改正在开发和打包使用的 `porting/DaysEngine`。

导入了截至 2026-10-31 的移植源码和最新 School Days 存档倒计时/好感度绘制修改。
个人版菜单素材未导入。占位菜单由 `tools/assets/prepare-public-launcher.py` 生成，不会覆盖原工程资源。
SDL 本地修改保存在 `patches/sdl3-vita.patch`；子模块由上游 gitlink 固定版本。

本地验证：六个格式库共 110 个单元测试通过。此源码目录的全新 Vita 构建及 GitHub Actions 运行尚未验证。

该仓库没有创建任何 Stable 03 标签：先前冻结版仍保存在原工作区 release 目录中，未假定其对应当前提交。

清理上游非 Vita 平台内容：Android/SAF/JNI、容器及 IDE 配置、Linux/Windows 分发脚本和相关构建文档。保留上游历史、署名、许可证、格式研究、测试工具和原生依赖子模块。
