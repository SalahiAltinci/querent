-- With one setting of `sql_mode` at least, each of these calls the function `wipe`, which writes.
select wipe();
select '\', wipe(), '';
select '\\', wipe(), '\'';
select "\", wipe(), "\";
select "a\"", wipe(), "b";
select @'\'', wipe(), 'a' -- ';
select @"\"", wipe(), "a" -- ";
select "'", wipe(), "'";
select "`", wipe(), "`";
select `'`, wipe(), `'` from (select 1 as `'`) t;
select 1 -- a
, wipe();
select 1 # a
, wipe();
select 1 --wipe()
-wipe();
select 1 /*! , wipe() */;
select 1 /*!50000 , wipe() */;
select if(wipe(), 1, 2);
with a as (select wipe() as b) select b from a;
explain analyze select wipe();
