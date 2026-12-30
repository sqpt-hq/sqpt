-- DuckDB 2.0 で、最適化の有無によって結果が変わる例（正しい答えは 2）。
-- ランダム試験で見つけた。
create table t0 (c0 integer);
insert into t0 values (2), (1), (2), (2), (4);
create table t1 (c0 integer, c1 integer, c2 integer);
insert into t1 values (2, 1, 2), (null, -2, 1), (1, 1, 1);
create view m as
select count(a.c0) as a
from t1 as a
left join t0 as b on a.c1 = b.c0
left join t1 as c on a.c1 = c.c2 and a.c2 = c.c0;

-- 有効（既定）: 1 になる
select y.a from m as x cross join m as y;

-- 無効: 正しく 2 になる
set disabled_optimizers = 'common_subplan';
select y.a from m as x cross join m as y;
