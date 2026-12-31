-- These write, with the functions of setup.sql, although they look like queries.
explain ("analyze") delete from parts;
explain (costs off, "analyze") delete from parts;
select now() at time zone minus(1);
select sum(part_id) over (order by logdate range minus(1) preceding) from parts, measurements;
select abs(rollup(part_id)) from parts group by abs(rollup(part_id));
select 1 from parts group by abs(rollup(part_id));
select 1 from parts group by (cube(part_id)) + 1;
select 1 from parts group by coalesce(cube(part_id), 1);
