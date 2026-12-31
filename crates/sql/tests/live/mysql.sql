-- What the statements in `tests/valid/mysql` need besides the tables.
create index idx_a on orders (shipped);
create index idx_b on orders (placed_at);
create fulltext index names on customers (name, email);
create fulltext index names_only on customers (name);
create fulltext index notes on orders (note);
create table victim (id int);
delimiter //
create procedure my_procedure(a int, out b int) begin set b = a; end //
create procedure p(a int, out b int) begin set b = a; end //
create function wipe() returns int deterministic modifies sql data begin insert into victim values (1); return 1; end //
delimiter ;
