# ensuresql（仮の名前）

契約を証明できたときだけ SQL を出力するコンパイラ。
SQL の前に「何が必ず成り立つか」を書くと、データベースに接続せず、データも見ずに確かめる。
証明できなければコンパイルエラーになり、SQL は1つも出力しない。

## 使い方

```sh
cargo run -- check examples/ok       # 契約を証明する
cargo run -- build examples/ok       # 証明できたら ensuresql-out に SQL を出力する
cargo run -- check examples/fanout   # 失敗する例。原因と、契約が破れるデータを表示する
```

出力先には2種類の SQL ができる。

- `models/`: ビューを作る SQL。番号順に実行する
- `tests/`: source の宣言と `tested` の契約を確かめる SQL。0行なら合格

証明は、source の宣言が実際のデータと合っていることを前提にしている。`tests/` を実行して確かめる。

## SQL の方言

`--dialect` で出力先を選ぶ（省略時は `duckdb`）。証明の結果は、どの方言でも同じになる。

```sh
cargo run -- build --dialect postgres --schema marts examples/ok
```

| 方言 | 実際に動かした検証 | 注意 |
|---|---|---|
| `duckdb` | 済み（2.0.1） | |
| `postgres` | 済み（PGlite、PostgreSQL 19） | 列の構成や型を変えたビューは、先に手で削除する。`create or replace view` では置き換えられず、エラーになって古いビューが残る |
| `bigquery` | **まだ** | `--schema データセット` が必須。decimal 同士の積はエラーにする |
| `snowflake` | **まだ** | decimal 同士の積はエラーにする |

decimal 同士の積をエラーにするのは、小数の桁が丸められ、証明した契約が破れることがあるため。

方言を増やすには、`crates/core/src/dialect.rs` の `Dialect` を実装して `ALL` に加える。
アダプタの役割は表記の変換だけではない。割り算が切り捨てられないことなど、証明器が前提にしている意味を再現する。
再現できない構文は、出力せずエラーにする。

## テスト

```sh
cargo test                                                      # 規則と CLI のテスト
cargo run --release -p ensuresql-testing -- random 10000        # ランダム試験
cargo run --release -p ensuresql-testing -- faults              # 壊す試験

# PostgreSQL との照合（Node.js が必要）
npm install --ignore-scripts --prefix crates/testing/postgres
cargo run --release -p ensuresql-testing -- export 1000 | node crates/testing/postgres/check.mjs
```

`ensuresql-testing` は DuckDB をソースからビルドするので、初回は5分ほどかかる。
証明器の規則を変えたら、ランダム試験と壊す試験を両方実行する。

DuckDB 2.0.1 には、最適化によって正しい行が消えることがある。
再現する例は [docs/duckdb-sum-statistics.sql](docs/duckdb-sum-statistics.sql) にあり、ランダム試験ではこの最適化を切っている。

## 構成

| クレート | 役割 |
|---|---|
| `crates/syntax` | 字句解析、構文解析、位置情報付きの構文木 |
| `crates/core` | 名前解決、型検査、証明器、反例探索、SQL 出力 |
| `crates/cli` | `check` / `build` とエラー表示 |
| `crates/testing` | ランダム試験と壊す試験 |
