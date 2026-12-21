# Pebrel 界面文案

Pebrel 的原生界面固定使用简体中文。旧配置中的 `language` 可继续保留，加载时忽略该项。终端子进程的语言环境、用户输入、命令输出和代码块的语法高亮语言保持原样。

## 添加或修改文案

可在界面代码中直接使用简体中文。需要复用或带参数的文案可放入 `pebrel_app/i18n/zh-CN.json`。`pebrel_app/build/i18n.rs` 在构建时检查键名、重复项、占位符和枚举名冲突，生成 `Message` 和静态字符串表。`UiLanguage::ZhCn.text` 直接索引静态表，`format` 负责替换命名参数。现有 `pick` 调用只取中文参数。新增文案无需提供其他语言的副本。

设置搜索的关键字存放在 `settings.search.terms` 中，可包含常用命令、产品名和搜索别名。GPUI 组件在应用启动时统一设置为 `zh-CN`。

## 验证

运行 `cargo test -p pebrel --test i18n_contract` 检查资源、旧配置兼容、文案格式、零分配查找及 64 KiB 小栈回归。
