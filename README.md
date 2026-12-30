# sqpt（SQL Proof Tool）

契約を証明できたときだけ SQL を出力するコンパイラ。
SQL の前に「何が必ず成り立つか」を書くと、データベースに接続せず、データも見ずに確かめる。
証明できなければコンパイルエラーになり、SQL は1つも出力しない。

## 使い方

```sh
cargo run -- check examples/ok       # 契約を証明する
cargo run -- build examples/ok       # 証明できたら sqpt-out に SQL を出力する
cargo run -- check examples/fanout   # 失敗する例。原因と、契約が破れるデータを表示する
```

出力先には2種類の SQL ができる。

- `models/`: ビューを作る SQL。番号順に実行する
- `tests/`: source の宣言と `tested` の契約を確かめる SQL。0行なら合格

証明は、source の宣言が実際のデータと合っていることを前提にしている。`tests/` を実行して確かめる。

## 契約の意味

契約の条件は「値があり、条件を満たす」という意味になる。NULL は「未設定」であり、`0` とは区別する。

| 契約 | NULL の行 |
|---|---|
| `ensures total >= 0` | 違反 |
| `ensures total is null or total >= 0` | 合格（未設定を許す） |
| `ensures status = 'cancelled' implies amount = 0` | `amount` が NULL なら違反。`status` が NULL の行は対象外 |

source の `check` だけは、データベースの CHECK 制約と同じ意味になる（NULL は合格）。

`implies` は、`case` と `coalesce` の分岐をたどって証明する。

`ensures label in ('有効', '取消')` は、とりうる値がこの中に限られることを証明する。候補は、source の `check (status in (...))`、整数の範囲、上流の契約から求める。

### `case` の漏れ

`else` のない `case` で、どの条件にも当てはまらない行がありうるときは、契約がなくても警告する（終了コードは変わらない）。わざと NULL にするときは `else null` と書く。`else 'その他'` のように受け皿があるものは、漏れとはみなさない。

例: `cargo run -- check examples/status`

### 関数

よく使う計算に名前を付けて、使い回せる。

```
function net_amount(amount int, cancelled_at date) returns int
ensures cancelled_at is not null implies result = 0
as
case when cancelled_at is not null then 0 else amount end;
```

- 契約は、どんな引数（NULL を含む）でも成り立つことを、定義した場所で証明する。`result` は関数の結果を表す
- 使う側では、計算式を展開して証明する。関数の契約に書いていない性質も証明できる
- 出力する SQL にも計算式を展開するので、データベースに関数は作らない
- 書けるのは、1つの値を返す計算だけ。`select`、集計、再帰、`tested` は書けない

例: `cargo run -- check examples/function`

### 最新の1行だけを残す

`row_number()` で番号を付け、1番だけを残すと、「顧客ごとに1行」のような grain を証明できる。

```
with numbered
grain change_id
as (
  select change_id, customer_id, plan,
    row_number() over (partition by customer_id order by changed_at desc, change_id desc) as n
  from plan_changes
)
select customer_id, plan
from numbered
where n = 1
```

- 並び順が同点になりうるときは警告する（終了コードは変わらない）。どの行が残るか決まらず、実行のたびに結果が変わることがあるため
- NULL は、`desc` でも最後に並べる。最初にするときは `nulls first` と書く。方言による違いが出ないように、出力する SQL には必ず位置を書く
- 書けるのは SELECT の列だけ。`rank()` や `sum(...) over (...)` など、ほかのウィンドウ関数と `qualify` には対応していない

例: `cargo run -- check examples/latest`

### 表を縦につなぐ（`union all`）

店舗とオンラインの注文のように、複数の表の行を1つにつなげる。

```
model all_orders
grain channel, order_id
as
select 'store' as channel, order_id, amount from store_orders
union all
select 'online' as channel, order_id, amount from online_orders;
```

- grain は、別々の SELECT の行が重ならないとわかるときだけ証明する。SELECT ごとに違う定数の列を加えるか、`where` の条件で値が重ならないように分ける
- 1行ごとの契約は、つなぐ SELECT のすべてで成り立つことを証明する
- 列は順番で対応するので、名前が違えばエラーにする。順番の間違いに気付けるようにするため
- 片方にしかない列は、もう片方で `null as 列名` と書ける
- 重複を除く `union` も使える。`intersect` と `except`、つないだ結果の合計の契約には対応していない

例: `cargo run -- check examples/union`

### grain が宣言と違うとき

grain を証明できないときは、出力の1行が実際には何を表すか、どの `JOIN` で行が増えたか、どう直せるかを示す。合計の契約でも、行を増やす `JOIN` を示す。
直し方の案は、適用すると行が増えなくなると確かめられたときだけ表示する。SQL は書き換えない。

例: `cargo run -- check examples/grain`

## SQL の方言

`--dialect` で出力先を選ぶ（省略時は `duckdb`）。
```sh
cargo run -- build --dialect postgres --schema marts examples/ok
cargo run -- check --dialect all examples/tax   # 方言を変えると何が変わるかを比べる
```

| 方言 | 実際に動かした検証 | 注意 |
|---|---|---|
| `duckdb` | 済み（2.0.1） | |
| `postgres` | 済み（PGlite、PostgreSQL 19） | 列の構成や型を変えたビューは、先に手で削除する。`create or replace view` では置き換えられず、エラーになって古いビューが残る |
| `bigquery` | **まだ** | `--schema データセット` が必須。decimal 同士の積が丸められることがある |
| `snowflake` | **まだ** | decimal 同士の積が丸められることがある |

方言による違いは、次のどれかになる。気づかないまま意味が変わることはないようにする。

- **変換する**: 同じ意味に書き換えられるもの。PostgreSQL の整数同士の割り算など
- **証明に反映する**: decimal 同士の積の丸めなど。丸めを考えても成り立つ契約だけを証明済みとし、値が変わりうる列は警告する
- **エラーにする**: 表せない桁数の定数など

方言を増やすには、`crates/core/src/dialect.rs` の `Dialect` を実装して `ALL` に加える。
アダプタの役割は表記の変換だけではない。割り算が切り捨てられないことなど、証明器が前提にしている意味を再現する。
再現できない違いは、証明に反映するか、エラーにする。

## エディタ

`sqpt lsp` は、エディタ用のサーバー（Language Server Protocol）として動く。書いている最中に `check` と同じ内容を表示する。

- 構文エラー、証明できない契約、`case` の漏れの表示。理由、契約が破れるデータ、直し方の案も読める
- 契約にカーソルを合わせると証明の状態、表の名前なら列と grain を表示
- 表の名前から定義への移動

### VS Code

拡張機能は公開していない。次のように、手元で作って入れる。

```sh
cargo install --path crates/cli
cd editors/vscode
npm install
npm run package
code --install-extension sqpt.vsix
```

`sqpt` に PATH が通っていないときは、設定の `sqpt.path` に場所を書く。

開いたフォルダ全体を1つのプロジェクトとして調べる。同じ名前の表が別々のディレクトリにあるときは、`sqpt.projects` で分ける（このリポジトリでは `examples/*` を指定している）。

### ほかのエディタ

`sqpt lsp` を標準入出力で起動するように設定する。`initializationOptions` に `{"projects": [...], "dialect": "duckdb"}` を渡せる。

## テスト

```sh
cargo test                                                      # 規則と CLI のテスト
cargo run --release -p sqpt-testing -- random 10000        # ランダム試験
cargo run --release -p sqpt-testing -- faults              # 壊す試験

# VS Code の拡張機能。普段の設定とは分けて、VS Code の画面を一時的に開く
cargo build && npm --prefix editors/vscode test

# PostgreSQL との照合（Node.js が必要）
npm install --ignore-scripts --prefix crates/testing/postgres
cargo run --release -p sqpt-testing -- export 1000 | node crates/testing/postgres/check.mjs
```

`sqpt-testing` は DuckDB をソースからビルドするので、初回は5分ほどかかる。`--no-default-features` を付けると、作り済みの DuckDB をダウンロードして使うので速い。
証明器の規則を変えたら、ランダム試験と壊す試験を両方実行する。

PR と `main` では、GitHub Actions が同じ試験を実行する（`.github/workflows/ci.yml`）。ランダム試験は件数を減らし、種を毎回変える。失敗したら、ログに出る種を指定して手元で再現する。

### DuckDB の不具合

DuckDB 2.0.1 の最適化には、正しい SQL の結果を変えるものがある。契約を証明できても、既定の設定で実行した結果が誤ることがある。ランダム試験で見つけたものは、どれも開発元に報告済みだった（2026-12-31 時点）。

| 原因の最適化 | 起きる条件 | 起きる問題 | 報告 | 例 |
|---|---|---|---|---|
| `statistics_propagation` | `LEFT JOIN` の右側が条件で空になり、その後の `sum` を比較する | `having sum(x) >= 2` などが常に偽になり、行が黙って消える | [#27641](https://github.com/duckdb/duckdb/issues/27641)、[#29456](https://github.com/duckdb/duckdb/issues/29456)（開発版では修正済み） | [SQL](docs/duckdb-sum-statistics.sql) |
| `common_subplan` | 同じ表を2回結合した集計を、1つの SQL の中で2回使う | 別の側の列が集計され、値が黙って変わる | [#28432](https://github.com/duckdb/duckdb/issues/28432)、[#30706](https://github.com/duckdb/duckdb/issues/30706)（未解決） | [SQL](docs/duckdb-common-subplan.sql) |
| `outer_join_simplification` | `LEFT JOIN` の右側の列を `is null` で絞り、後の結合条件の `or` の中でも使う | 内部エラーで止まるか、行が黙って消える | [#27652](https://github.com/duckdb/duckdb/issues/27652)（未解決） | 報告を参照 |

避けるには、SQL を実行する前に `set disabled_optimizers = 'statistics_propagation,common_subplan,outer_join_simplification';` を実行する。DuckDB 向けの `build` でも、この注意を表示する。
ランダム試験では、上の2つを切っている。内部エラーが起きたデータは、最適化をすべて切って照合し直す。

## 構成

| 場所 | 役割 |
|---|---|
| `crates/syntax` | 字句解析、構文解析、位置情報付きの構文木 |
| `crates/core` | 名前解決、型検査、証明器、反例探索、SQL 出力 |
| `crates/cli` | `check` / `build` / `lsp` とエラー表示 |
| `crates/testing` | ランダム試験と壊す試験 |
| `editors/vscode` | VS Code の拡張機能 |
