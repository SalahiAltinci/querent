-- From the SQL Language Reference and the PL/SQL Language Reference of Oracle 23ai, in our own
-- words. `tests/servers.rs` asks a server.
select * from dual;
select sysdate, systimestamp, user, rownum from dual;
select 1 + 1 from dual;
select o.id, o.note from orders o where rownum <= 10;
select o.*, c.name from orders o, customers c where o.customer_id = c.id(+);
select o.id from orders o, order_lines l where l.order_id (+) = o.id and l.quantity (+) > 5;
select id, name from customers order by name nulls first fetch first 10 rows only;
select id from customers offset 5 rows fetch next 10 percent rows with ties;
select "Id", "date" from "Mixed Case" m where m."Id" = 1;
select customer_id, count(*) from orders group by customer_id having count(*) > 1;
select customer_id, shipped, sum(id) from orders group by rollup (customer_id, shipped);
select name, level, sys_connect_by_path(name, '/') path from customers start with manager_id is null connect by prior id = manager_id order siblings by name;
select connect_by_root name, connect_by_isleaf from customers connect by nocycle manager_id = prior id;
select level as n from dual connect by level <= 10;
select q'[it's]', q'{a}', nq'!x!', n'y' from dual;
select to_char(placed_at, 'YYYY-MM-DD'), to_date('2020-01-01', 'YYYY-MM-DD'), trunc(sysdate, 'MM') from orders;
select nvl(note, '-'), nvl2(note, 1, 0), decode(shipped, 1, 'yes', 0, 'no', '?') from orders;
select case when shipped = 1 then 'yes' else 'no' end shipped_text from orders;
select listagg(name, ', ') within group (order by name) from customers;
select listagg(distinct name, ', ' on overflow truncate) within group (order by name) from customers;
select max(name) keep (dense_rank first order by created_at) from customers;
select id, row_number() over (partition by customer_id order by placed_at desc) rn from orders;
select sum(quantity) over (order by order_id rows between unbounded preceding and current row) from order_lines;
select last_value(id ignore nulls) over (order by id), lag(id) ignore nulls over (order by id) from orders;
select id from orders minus select order_id from order_lines;
select id from orders union all select id from customers order by 1;
with t as (select id, note from orders) select t.id, t.note from t;
with t (n) as (select 1 from dual union all select n + 1 from t where n < 5) select n from t;
with t as (select /*+ materialize */ customer_id, count(*) cnt from orders group by customer_id) select c.name, t.cnt from t join customers c on c.id = t.customer_id;
select * from (select o.*, rownum rn from orders o) where rn between 1 and 10;
select o.id, x.total from orders o cross apply (select sum(quantity) total from order_lines l where l.order_id = o.id) x;
select o.id, x.total from orders o outer apply (select sum(quantity) total from order_lines l where l.order_id = o.id) x;
select id from orders as of timestamp (systimestamp - interval '10' minute);
select * from visits partition (p1) where id = 1;
select * from orders sample (10);
select * from orders sample block (10) seed (1);
select * from (select customer_id, shipped from orders) pivot (count(*) for shipped in (0 as open, 1 as done));
select * from orders@remote where id = 1;
select column_value from table(sys.odcinumberlist(1, 2, 3));
select t.column_value from table(my_package.split('a,b')) t;
select order_seq.nextval, order_seq.currval from dual;
select my_package.my_function(id), my_function, shop.my_package.my_function(1) from orders;
select id from orders for update of shipped nowait;
select id from orders for update skip locked;
select id from orders where note like 'a%' escape '\' or regexp_like(note, '^a', 'i');
select extract(year from placed_at), placed_at at time zone 'UTC', interval '1' day, interval '1-2' year to month from orders;
select cast(id as varchar2(10)), cast(note as number default 0 on conversion error), to_number('1' default 0 on conversion error) from orders;
select date '2020-01-01', timestamp '2020-01-01 10:00:00', 1e3, 1.5f, 2d from dual;
select json_value(data, '$.a' returning number), json_query(data, '$.b' with wrapper) from products where data is json;
select jt.a from products p, json_table(p.data, '$[*]' columns (a number path '$.a')) jt;
select json_object('id' value id, 'note' value note absent on null), json_arrayagg(id order by id) from orders group by id, note;
select xmlelement("a", xmlattributes(id as "b"), note).getclobval() from orders;
select x.a from xmltable('/r/a' passing xmltype('<r/>') columns a varchar2(10) path '.') x;
select rowid, ora_rowscn, o.rowid from orders o;
select c.name from customers c where c.id in (select customer_id from orders) and exists (select null from orders where customer_id = c.id);
select * from customers where (id, name) in (select id, name from products);
select id || '-' || note as label, mod(id, 2), id * 2 from orders;
select id as "Order Number", note "Note" from orders;
select unique customer_id from orders;
select count(*) over () from orders where note is not null and shipped != 1 and id ^= 2 and id <> 3;
select * from orders natural join customer_totals;
select customer_id, total from orders join customer_totals using (customer_id) where total > 1;
select cast(multiset(select quantity from order_lines l where l.order_id = o.id) as sys.odcinumberlist) from orders o;
select cursor(select id from order_lines) from orders;
select * from orders match_recognize (partition by customer_id order by placed_at measures first(a.id) as first_id one row per match pattern (a b+) define b as b.id > prev(b.id));
select :id, :"b" from orders where id = :id;
insert into orders (id, customer_id, placed_at) values (order_seq.nextval, 1, sysdate);
insert into orders values (1, 1, systimestamp, default, null) returning id into :new_id;
insert into orders (id, customer_id, placed_at) select id, id, sysdate from customers;
insert all into orders (id, customer_id, placed_at) values (1, 1, sysdate) into order_lines (order_id, product_id, quantity) values (1, 1, 1) select * from dual;
insert first when id > 1 then into orders (id) values (id) else into customers (id) values (id) select id from products;
insert into orders (id, note) values (1, 'a') log errors into err_orders ('x') reject limit unlimited;
insert /*+ append */ into orders select * from orders;
update orders set shipped = 1 where id = 1;
update orders o set (note, shipped) = (select name, 1 from customers c where c.id = o.customer_id) where exists (select 1 from customers c where c.id = o.customer_id);
update (select o.note, c.name from orders o join customers c on c.id = o.customer_id) set note = name;
update orders set note = 'x' where id = 1 returning note into :n;
delete from orders where id = 1;
delete orders where id = 1;
delete from orders o where o.placed_at < add_months(sysdate, -12);
merge into customers c using (select 1 id, 'a' name from dual) s on (s.id = c.id) when matched then update set c.name = s.name where s.id > 0 delete where c.name is null when not matched then insert (id, name) values (s.id, s.name);
create table t4 (id number generated always as identity primary key, name varchar2(10 char) not null, constraint c1 check (id > 0)) tablespace users;
create global temporary table t5 on commit preserve rows as select * from orders;
create or replace view v1 as select id, note from orders with read only;
create or replace force view v2 (a, b) as select id, name from customers;
create index i1 on orders (customer_id, upper(note)) online;
create sequence s1 start with 1 increment by 1 cache 20 nocycle;
create synonym s for orders;
create materialized view m1 refresh complete on demand as select id from orders;
alter table orders add (extra number, other date);
alter table orders modify shipped number(2) not null;
alter table orders drop column note;
alter session set nls_date_format = 'YYYY-MM-DD';
truncate table orders;
comment on table orders is 'All orders; really';
grant select on orders to public;
explain plan for select * from orders;
lock table orders in exclusive mode;
set transaction read only;
savepoint a;
rollback to savepoint a;
commit;
begin
  update orders set note = 'x' where id = 1;
  if sql%rowcount = 0 then
    raise_application_error(-20000, 'missing');
  end if;
end;
/
declare
  v_count number;
  cursor c is select id from orders;
begin
  select count(*) into v_count from orders;
  for r in c loop
    dbms_output.put_line(r.id);
  end loop;
exception
  when others then null;
end;
/
create or replace function f1(p_id in number) return number is
  v number := 1;
begin
  return v + p_id;
end f1;
/
create or replace package pkg as
  procedure a;
  function b return number;
end pkg;
/
create or replace package body pkg as
  procedure a is begin null; end;
  function b return number is begin return 1; end;
end pkg;
/
create or replace trigger trg before insert on orders for each row
begin
  :new.id := order_seq.nextval;
end;
/
exec dbms_stats.gather_table_stats(user, 'ORDERS');
call my_package.do_it(1);
drop table orders cascade constraints purge;
