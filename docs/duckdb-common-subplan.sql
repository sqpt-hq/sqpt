-- In DuckDB 2.0, the result of this query depends on an optimizer (the correct answer is 2).
-- Found by our random tests.
create table t0 (c0 integer);
insert into t0 values (2), (1), (2), (2), (4);
create table t1 (c0 integer, c1 integer, c2 integer);
insert into t1 values (2, 1, 2), (null, -2, 1), (1, 1, 1);
create view m as
select count(a.c0) as a
from t1 as a
left join t0 as b on a.c1 = b.c0
left join t1 as c on a.c1 = c.c2 and a.c2 = c.c0;

-- On (the default): returns 1
select y.a from m as x cross join m as y;

-- Off: returns 2, which is correct
set disabled_optimizers = 'common_subplan';
select y.a from m as x cross join m as y;
