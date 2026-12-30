-- Names that several tables have, where the output of the query decides.
select o.id from orders o join customers c on c.id = o.customer_id order by id;
select o.id, c.name from orders o join customers c on c.id = o.customer_id order by name, id desc;
select o.* from orders o join customers c on c.id = o.customer_id order by id;
select distinct o.id from orders o join customers c on c.id = o.customer_id order by id;
select distinct on (id) o.id, c.name from orders o join customers c on c.id = o.customer_id;
select distinct on (o.id) o.id, c.name from orders o join customers c on c.id = o.customer_id order by id;
select o.id from orders o join customers c on c.id = o.customer_id group by o.id order by id;
select c.id, count(*) from customers c join orders o on o.customer_id = c.id group by c.id order by id;
select a.id from customers a join customers b on b.referred_by = a.id order by id;
select a.id as x, b.id from customers a, customers b order by x, id;
select o.id + 1 as id from orders o join customers c on c.id = o.customer_id order by id;
select (o.id) from orders o join customers c on c.id = o.customer_id order by (id);
select x.id from (select 1 id) x, (select 2 id) y order by id;
create view names_view as select o.id from orders o join customers c on c.id = o.customer_id order by id;
-- A row without a partner has the columns of one table.
merge into orders t using customers s on t.id = s.id when not matched then insert (id, customer_id) values (id, id);
merge into orders t using customers s on t.id = s.id when not matched by target and id > 5 then insert (id, customer_id) values (id, id);
merge into orders t using customers s on t.id = s.id when matched and t.id > 1 then delete when not matched by source and id > 5 then update set note = note || 'x';
-- Keywords that are only names here.
select id like from orders;
select id is, note not, note and, note or from orders;
select id select from orders;
select id delete from orders;
select delete, deleted.delete from (select 1 as delete) deleted;
select 1 and;
with recursive as (select 1 a) select a from recursive;
with recursive (a) as (select 1) select a from recursive;
-- Letters by their number.
select u&"\0069d", u&"n\+00006fte" from orders;
select u&"!0069d" uescape '!' from orders;
