-- DuckDB 2.0.1 で、最適化の有無によって結果が変わる例（正しい答えは1行）。
-- ランダム試験で見つけた。
create table s0 (c0 integer, c1 integer);
insert into s0 values (1, 0), (4, 2), (2, 2), (-1, 2);

-- 有効（既定）: 0行になる
select count(distinct t1.c1) as n
from s0 as t0 left join s0 as t1 on t1.c0 = -2
group by t1.c0 + -2
having sum(t0.c1) >= 2;

-- 無効: 正しく1行（n = 0）になる
set disabled_optimizers = 'statistics_propagation';
select count(distinct t1.c1) as n
from s0 as t0 left join s0 as t1 on t1.c0 = -2
group by t1.c0 + -2
having sum(t0.c1) >= 2;
