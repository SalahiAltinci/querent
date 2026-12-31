-- What the statements in `tests/valid/oracle` need besides the tables.
create type t_ids as table of number;
/
create type t_names as table of varchar2(100);
/
create type person as object (name varchar2(100), member function getname return varchar2);
/
create type body person as member function getname return varchar2 is begin return name; end; end;
/
create type address as object (city varchar2(100));
/
create type inhabitant as object (addr address, member function getname return varchar2);
/
create type body inhabitant as member function getname return varchar2 is begin return 'x'; end; end;
/
create table persons of person;
create table people of inhabitant;
create function split(list varchar2) return t_names is begin return t_names(list); end;
/
create function my_function return number is begin return 1; end;
/
create procedure p(a number) is begin null; end;
/
create package my_package as
  function split(list varchar2) return t_names;
  function my_function(a number) return number;
  procedure do_it(a number);
end;
/
create package body my_package as
  function split(list varchar2) return t_names is begin return t_names(list); end;
  function my_function(a number) return number is begin return a; end;
  procedure do_it(a number) is begin null; end;
end;
/
exec dbms_errlog.create_error_log('ORDERS', 'ERR_ORDERS')
exec dbms_errlog.create_error_log('CUSTOMERS', 'ERR')
create table victim (id number);
create function wipe return number is
  pragma autonomous_transaction;
begin
  insert into victim values (1);
  commit;
  return 1;
end;
/
create package tools as
  function wipe return number;
  function wipes return t_ids;
end;
/
create package body tools as
  function wipe return number is
    pragma autonomous_transaction;
  begin
    insert into victim values (1);
    commit;
    return 1;
  end;
  function wipes return t_ids is
    a number := wipe();
  begin
    return t_ids(a);
  end;
end;
/
