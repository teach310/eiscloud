# eisdrive の Mac 用常駐アプリの試作

「Mac で、お金をかけず、小さいメモリで常駐できるか」を実物で確認するためのもの。本物の同期も、サーバーとの通信もない。
結果は [REPORT.md](REPORT.md)。サーバーとは別の Cargo の組で、ルートの `Cargo.toml` / `Cargo.lock` には入らない。

## 中身

- `crates/core`: 見張り、控えとの比べ、キーチェーン、自動起動、ゴミ箱、メニューバーのアイコン。画面の部品に関わらない
- `crates/app-slint`: 設定の窓を Slint で作る案
- `crates/app-web`: 設定の窓を OS の WebView（tao + wry）で作る案

どちらも、ふだんはアイコンだけのプロセスが常駐し、設定の窓は別のプロセスで開いて、閉じたら終わる。`--same-process` を付けると、比べるために同じプロセスで開く。

## 動かす

`scripts/` のものは、`PATH` と `DEVELOPER_DIR` を自分の中だけで変える。試験で書くのは `~/eisdrive-trial` の中だけ（自動起動の試験は `~/Library/LaunchAgents` に1つ置き、終わると消す）。

| すること | コマンド |
|---|---|
| `.app` を作る | `scripts/bundle.sh slint`（または `web`）→ `target/bundle/` |
| キーチェーンの試験 | `scripts/check-keychain.sh` |
| 自動起動の試験 | `scripts/check-autostart.sh` |
| メモリと CPU | `python3 scripts/measure.py slint separate 3`（`web`、`same` も） |
| オーナーの操作が要る確認 | `scripts/owner-check.sh`（手順は REPORT.md） |
| 見張りの測定 | `<アプリの実行ファイル> tool bench 10`、`tool bench-many 10000`、`tool bench-large 1024` |
| 名前の試験 | `tool names` |
| 止まっていた間の変化 | `tool keep` → 変える → `tool compare` |
| ゴミ箱 | `tool trash <~/eisdrive-trial の中のパス>` |

`owner-check.sh` のほかは、先に `mkdir ~/eisdrive-trial` をする。

## 入れた依存と理由

版は全部 `=` で固定した。

| 名前 | 理由 |
|---|---|
| `notify` | フォルダの見張り。Mac は FSEvents、Windows と Linux はそれぞれの仕組みを、同じ書き方で使える |
| `tray-icon` | メニューバー（Windows は通知領域）のアイコンとメニュー |
| `trash` | ゴミ箱への移動。3つの OS に対応 |
| `auto-launch` | 自動起動の登録。3つの OS に対応 |
| `smappservice-rs` | `auto-launch` が中で使っているもの。登録の状態を詳しく読むために直接も使う |
| `security-framework` | キーチェーン。許可の窓を出さずに失敗させる機能も使う |
| `slint`、`winit` | 比べる案1。`winit` は、Slint が中で使っているものを、常駐の側で直接使う |
| `tao`、`wry` | 比べる案2。Tauri の土台と同じ窓と WebView |

自分のコードに `unsafe` はない（`unsafe_code = "deny"`）。Slint の窓の定義から作られるコードと、依存の中では使われている。
