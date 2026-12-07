# Eagle Inpaint Replacer

[English](README.md) | [日本語](README.ja.md) | [简体中文](README.zh-CN.md) | [한국어](README.ko.md)

![Eagle Inpaint Replacer](assets/banner.jpg)

Eagle Inpaint Replacer は、Eagle ライブラリの画像を NovelAI V5 のインペイントで編集できる Windows アプリです。マスクと下塗りを別々のレイヤーに描き、候補を 1〜4 枚生成してマスク周辺の変更前後を比較できます。生成候補を仮ベースにして編集を続けることもできます。

本プロジェクトは非公式で、NovelAI（Anlatan）および Eagle（OGDesign）とは提携していません。

## インストールと検証

[リリース](../../releases)から `eagle-inpaint-replacer.exe` と `SHA256SUMS.txt` をダウンロードしてください。実行ファイルは未署名のため、Windows SmartScreen が警告を表示する場合があります。起動前にハッシュが `SHA256SUMS.txt` と一致することを確認するか、対応するリリースタグのソースコードから自分でビルドしてください。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\eagle-inpaint-replacer.exe
```

## 初回設定と編集

1. Eagle を起動してライブラリを開きます。既定の API 接続先は `http://localhost:41595` です。変更する場合は **設定** で保存し、本アプリを再起動してください。
2. **設定** で `pst-` から始まる NovelAI API トークンを Windows 資格情報マネージャーへ保存し、接続テストを行います。環境変数 `NAI_API_TOKEN` が設定されている場合はそちらが優先されます。
3. **設定** で Eagle ライブラリの外にあるフォルダを選択し、バックアップ先として確定します。上書きと復元が使えるようになります。初期状態では試行モードが有効です。
4. Eagle のフォルダを閲覧または検索し、画像を開きます。マスクを描き、必要に応じて下塗りします。モデル、ガイダンススケール、サンプラーを選びます。V5 Full のステップ数は 1〜28 です。V5 Full Medium は 14 ステップと Euler Ancestral に固定され、ネガティブプロンプトは無効です。
5. Anlas の見積もりを確認し、候補を生成・比較します。書き込む場合は **設定** で試行モードを解除し、**この候補で Eagle を上書き** を選択します。

上書きすると Eagle ライブラリ内の元ファイルが置き換わります。ライブラリは別途バックアップしてください。アプリは上書き前に最初の原画を保全し、直近の履歴を最大 5 世代まで保持します。上書きの取り消しや最初の原画への復元ができます。JPEG は適用時に再圧縮されます。

Anlas は概算です。有料リクエストを承認する前に、見積もりと NovelAI の残高・利用状況を確認してください。発生した料金は利用者の負担です。有料生成は初期状態で無効です。アプリは残高、リクエスト・セッション上限、承認額を確認し、料金の確認が必要な場合は生成をロックします。

### キーボードショートカット

- `M` マスク、`B` 下塗り、`I` または Alt＋クリックでスポイト、`E` 消しゴム。
- `[` と `]` でブラシサイズを変更できます。キャンバス上でホイールを回すとカーソルを中心に拡大・縮小します。Space＋ドラッグまたは中ボタンドラッグで移動し、**フィット**で元の表示に戻します。Ctrl＋Z で編集中のレイヤーの筆跡を取り消します。
- エディタでは左右矢印キーまたは `A` / `D` で画像を切り替えます。候補のプレビューでは左右矢印キーで候補を切り替え、Space で変更前後を比較し、Esc で閉じます。

## ソースからビルド

Windows 10 または 11、WebView2、現行安定版の Rust MSVC ツールチェーン、Visual Studio Build Tools の **C++ によるデスクトップ開発** が必要です。リポジトリのルートで実行します。

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
Set-Location src-tauri
cargo build --release --locked --features tauri/custom-protocol
```

実行ファイルは `src-tauri/target/release/eagle-inpaint-replacer.exe` に出力されます。コードと翻訳の検証方法は [コントリビューションガイド](CONTRIBUTING.md)を参照してください。本プロジェクトは [MIT ライセンス](LICENSE)で配布されています。
