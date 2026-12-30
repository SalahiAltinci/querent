create table customers (
    id integer primary key,
    name text not null,
    email text,
    created_at text default current_timestamp,
    referred_by integer references customers (id)
);
create table products (
    id integer primary key,
    name text not null,
    price real not null,
    attributes text
);
create table orders (
    id integer primary key,
    customer_id integer not null references customers (id),
    placed_at text not null,
    shipped integer not null default 0,
    note text
);
create table order_lines (
    order_id integer not null references orders (id),
    product_id integer not null references products (id),
    quantity integer not null default 1,
    primary key (order_id, product_id)
);
create table "Report Data" (
    Id integer primary key,
    "order" text
);
create table order_ids (id integer);
create view customer_totals (customer_id, name, total) as
    select c.id, c.name, 0 from customers c;
