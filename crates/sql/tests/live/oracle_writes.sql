-- Each of these calls a function that writes. In Oracle, it needs no parentheses.
select wipe from dual;
select wipe() from dual;
select tools.wipe from dual;
select shop.wipe from dual;
select shop.tools.wipe from dual;
select "WIPE" from dual;
select (select wipe from dual) from dual;
select dummy from dual where wipe = 1;
select level from dual connect by level < 3 order by wipe;
select dummy from dual d where exists (select 1 from dual where wipe = 1);
select b from (select wipe b from dual);
with a as (select wipe b from dual) select b from a;
with r (a) as (select 1 from dual union all select wipe + 1 from r where a < 2) select a from r;
select * from table(tools.wipes);
select 1 from dual union all select wipe from dual;
select max(dummy) keep (dense_rank first order by tools.wipe) from dual;
select case when wipe = 1 then 1 end from dual;
select d.dummy, x.a from dual d cross apply (select wipe a from dual) x;
