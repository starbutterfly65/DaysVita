# 启动时字体解压错误处理修正 — 2026-11-04

实机 FTP 日志：analysis/hardware-startup-error-2026-11-04/daysengine.log、native-errors.log；崩溃文件 psp2core-1793796611-0x000bd42287-eboot.bin.psp2dmp。已下载已安装 eboot.bin，其 SHA-256 与上一轮 transition-fix VPK 内 eboot 完全一致，排除了装错包。

启动到 VFS 挂载、FFmpeg 版本打印后中止。native-errors 记录 realloc 192937984 字节失败，当时 heap_used=186287072、heap_free=850976。不要直接把 caller 的原始地址交给链接时 ELF 查符号：本次模块实际加载于 0x81078000，比 ELF 的 0x81000000 偏移 0x78000。

按加载偏移修正转储栈地址后，调用链包含 shared_font → alloc::fmt::format → miniz_oxide::inflate::DecompressError::Debug → Vec<u8>::Debug → String 扩容 → 分配失败 → abort。原 shared_font 使用 format!("embedded font inflate: {err:?}")；miniz 的错误结构拥有完整的部分输出，Debug 会逐字节打印它。这证明了字体解压错误被放大成巨大的二次分配。转储不足以解释本次字体解压最初为什么失败；不能据此宣称资源损坏或已经解决所有底层解压问题。

修改：

- 新增 ui/font_inflate.rs，使用固定输出切片解压嵌入字体，输出长度 43873690 字节，与当前资产一致。字体资产更新时需更新长度常量；回归测试验证完整嵌入资产。
- try_reserve_exact 使申请失败转为小型可报告错误。解压保持 zlib/checksum 校验，拒绝超长、截断、校验不符和长度不符结果。
- 失败结果只持有状态或长度，不持有完整部分输出；shared_font 仅记录短的 Display 错误。正常路径不再靠 Vec 翻倍增长到约 66 MiB 才容纳 42 MiB 字体。
- 启动日志增加压缩长度与预期输出长度，便于下一次实机复测分辨字体阶段。
- 保留上一轮口型增量分析、短片预读及原地 RGB 转换改动。

验证：44 项主机回归测试通过。新增测试对完整嵌入字体与原解压结果逐字节比较，验证固定输出大小；损坏校验和、截断流、输出不足、长度错误和分配容量错误均返回短错误。Vita 原生构建和 VPK 校验另见随包构建记录；未自动替换实机应用或声称实机启动验证通过。
