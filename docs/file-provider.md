# Mac 版で File Provider を使わない理由

**決定（オーナー、2027-01-02）：Mac 版の eisdrive は、macOS の File Provider を使わない。** ふつうのフォルダを自分で見張り、読み書きする、今の方式を続ける。

File Provider は、クラウドのフォルダを Finder に出すための macOS の公式の仕組み。iCloud Drive、Dropbox、Google Drive（ストリーミング）が使っている。

## 理由

- **一番の利点を使わない。** File Provider の一番の利点は、中身を Mac に置かないファイルも Finder に見せられること。eisdrive では、Mac に置かないフォルダは表示しないと決めた
- **大手が移った事情が当てはまらない。** Dropbox と OneDrive は、この「中身のないファイル」に使っていた部品が [macOS 12.3 で使えなくなり](https://www.macrumors.com/2022/01/27/macos-12-3-deprecates-dropbox-onedrive-kexts/)、File Provider に替えた。全部を Mac に置く方式には、この制約がない。Google Drive も「ミラーリング」を[別の方式で残している](https://support.google.com/drive/answer/13401938?hl=en)

| | 今の方式 | File Provider |
|---|---|---|
| 置き場所 | 自由に選べる | `~/Library/CloudStorage` の中に固定 |
| 中身を Mac に残すか | eisdrive が決める | 空きが減ると macOS が外すことがある |
| メモリ | アプリ全体で 13〜16MB（実測、phys_footprint） | 拡張だけで約 30MB（[別の開発者の記録](https://github.com/valkyrianlabs/vaulthalla-desktop/issues/2)、RSS。測り方が違うので目安） |
| 署名 | 簡易な署名（ad-hoc）でよく、期限がない | 簡易な署名で動くかは未確認。無料の Apple ID の署名なら、証明書の更新が要る |
| Windows と Linux | 同期の判断（`drive/`、`drive-sync/`）を共通で使える | Mac だけ別の作りになる |

## あきらめること

- 中身を Mac に置かないファイルを Finder に見せ、開いたときに取ってくること
- Finder のサイドバーの「場所」に出ること。代わりに、フォルダを「よく使う項目」へ手で置く

## 考え直すとき

- 「全部は Mac に入りきらないが、Finder では全部を見たい」となったとき
- macOS が変わり、今の方式でフォルダを見張ることや書くことができなくなったとき
