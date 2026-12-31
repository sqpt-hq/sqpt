-- In DuckDB 2.0.1, the result of this query depends on an optimizer (the correct answer is one row).
-- Found by our random tests.
create table s0 (c0 integer, c1 integer);
insert into s0 values (1, 0), (4, 2), (2, 2), (-1, 2);

-- On (the default): returns 0 rows
select count(distinct t1.c1) as n
from s0 as t0 left join s0 as t1 on t1.c0 = -2
group by t1.c0 + -2
having sum(t0.c1) >= 2;

-- Off: returns one row (n = 0), which is correct
set disabled_optimizers = 'statistics_propagation';
select count(distinct t1.c1) as n
from s0 as t0 left join s0 as t1 on t1.c0 = -2
group by t1.c0 + -2
having sum(t0.c1) >= 2;
