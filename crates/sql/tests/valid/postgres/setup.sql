create schema archive;
create table customers (
    id integer primary key,
    name text not null,
    email text,
    created_at timestamptz not null default now(),
    referred_by integer references customers (id)
);
create table products (
    id integer primary key,
    name text not null,
    price numeric(10, 2) not null,
    attributes jsonb,
    tags text[]
);
create table orders (
    id integer primary key,
    customer_id integer not null references customers (id),
    placed_at timestamptz not null default now(),
    shipped boolean not null default false,
    note text
);
create table order_lines (
    order_id integer not null references orders (id),
    product_id integer not null references products (id),
    quantity integer not null default 1,
    primary key (order_id, product_id)
);
create table "Report Data" (
    "Id" integer primary key,
    "order" text,
    "größe" numeric
);
create table events (
    id bigint generated always as identity,
    kind text not null,
    payload jsonb not null,
    at timestamptz not null default now(),
    during tstzrange
);
create table archive.orders (
    id integer primary key,
    customer_id integer not null,
    archived_on date not null
);
create table archive.batches (
    id integer primary key default 1,
    started_on date
);
create view customer_totals (customer_id, name, total) as
    select c.id, c.name, sum(l.quantity * p.price)
    from customers c
    join orders o on o.customer_id = c.id
    join order_lines l on l.order_id = o.id
    join products p on p.id = l.product_id
    group by c.id, c.name;
create sequence ticket_seq;
create function label(o orders) returns text language sql stable as $$ select 'Order ' || o.id $$;
create function archive_order(id integer) returns integer language sql as $$ select id $$;
