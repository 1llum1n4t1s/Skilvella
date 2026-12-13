# Skilvella アイコン

Grok Imagineで生成した、S字のガラスリボンが透明なクリスタルを挟むアイコンです。配色はインディゴとティールです。生成時のプロンプトは [prompt.txt](prompt.txt) に保存しています。黒背景で生成してから構図を詰め、背景を透過して正方形に切り抜きました。APIキーを使う生成は使用していません。

| ファイル | 用途 |
| --- | --- |
| `skilvella.png` | 生成マスター、1044×1044、透過RGBA |
| `icon-16.png` ～ `icon-1024.png` | 各表示サイズ用の透過PNG |
| `skilvella.ico` | 16・20・24・32・48・64・128・256px入り。favicon・Windowsタスクトレイ・Windows実行ファイルのアイコン向け |
| `skilvella.icns` | Macのアプリアイコン向け |

PNGへのリサイズとICO/ICNSへの形式変換だけを行っています。faviconと画面ヘッダー、Windowsのタスクトレイ、Macのメニューバーはこの素材を使用しています。トレイ用アイコンは実行ファイルに同梱するため、起動時に画像ファイルの配置は不要です。Windows版の本体（`skilvella.exe`）には、`build.rs` がICOをリソースとして埋め込みます。スタートメニューのショートカットやExplorerの表示はこのアイコンを使います。

PNGとICOの再書き出しは [開発手順](../../docs/DEVELOPMENT.md#アイコン素材) を参照してください。ICNSは同じPNGを束ねたもので、Macでは標準の `iconutil` で作成できます。
