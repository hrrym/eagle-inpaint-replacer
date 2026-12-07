# Eagle Inpaint Replacer

[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [한국어](README.ko.md)

![Eagle Inpaint Replacer](assets/banner.jpg)

Eagle Inpaint Replacer 是一款 Windows 桌面应用，可用 NovelAI V5 局部重绘编辑 Eagle 库中的图像。你可以在独立的图层绘制蒙版与底色，生成 1–4 张候选图，对比蒙版周围修改前后的效果，并将候选图用作临时底图以继续编辑。

本项目为非官方项目，与 NovelAI（Anlatan）和 Eagle（OGDesign）均无隶属或合作关系。

## 安装与验证

从[发布页](../../releases)下载 `eagle-inpaint-replacer.exe` 和 `SHA256SUMS.txt`。可执行文件未经签名，Windows SmartScreen 可能显示警告。运行前请核对哈希与 `SHA256SUMS.txt` 中的值，或用对应发布标签的源代码自行构建。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\eagle-inpaint-replacer.exe
```

## 设置与编辑

1. 启动 Eagle 并打开一个库。默认 API 地址为 `http://localhost:41595`。如需更改，请在**设置**中保存地址，然后重启此应用。
2. 在**设置**中，将以 `pst-` 开头的 NovelAI API 令牌保存到 Windows 凭据管理器，然后测试连接。若设置了 `NAI_API_TOKEN` 环境变量，则优先使用它。
3. 在**设置**中选择 Eagle 库以外的文件夹并确认为备份位置，即可启用替换与撤销。初始状态下已启用试运行。
4. 浏览或搜索 Eagle 文件夹并选择图像。绘制蒙版，按需添加底色。选择模型、引导强度和采样器。此应用为 V5 Full 提供 1–28 步。V5 Full Medium 固定使用 14 步和 Euler Ancestral，且不支持负面提示词。
5. 查看 Anlas 预估后生成并比较候选图。如需写入，请在**设置**中关闭试运行，然后选择**用此候选图替换 Eagle 图像**。

替换会覆盖 Eagle 库中的原文件。请另外备份整个库。应用在替换前保存最初的原图，并保留最多五个较早版本。你可以撤销替换或恢复最初的原图。应用时会重新压缩 JPEG 图像。

Anlas 费用仅为预估。批准付费请求前，请核对预估费用以及 NovelAI 余额和用量。产生的费用由你承担。付费生成默认关闭。应用会检查余额、每次请求与每次会话的上限以及你批准的金额，并在需要核对费用时锁定生成。

### 键盘快捷键

- `M` 蒙版，`B` 底色，`I` 或 Alt + 单击取色，`E` 橡皮擦。
- `[` 和 `]` 调整画笔。在画布上滚动鼠标滚轮，以光标为中心缩放。空格 + 拖动或中键拖动可平移。点击**适应**重置视图。Ctrl + Z 撤销当前图层的一个笔画。
- 编辑时，用左右方向键或 `A` / `D` 切换图像。预览候选图时，用左右方向键切换候选图，空格切换修改前后，Esc 关闭预览。

## 从源代码构建

需要 Windows 10 或 11、WebView2、当前稳定版 Rust MSVC 工具链以及带有**使用 C++ 的桌面开发**工作负载的 Visual Studio Build Tools。在仓库根目录运行：

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Set-Location src-tauri
cargo build --release --locked --features tauri/custom-protocol
```

可执行文件位于 `src-tauri/target/release/eagle-inpaint-replacer.exe`。代码与翻译的验证方法请参阅[贡献指南](CONTRIBUTING.md)。本项目采用 [MIT 许可证](LICENSE)发布。
