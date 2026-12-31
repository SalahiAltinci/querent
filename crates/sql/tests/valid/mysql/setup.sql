create table customers (
    id int primary key,
    name varchar(100) not null,
    email varchar(200),
    created_at timestamp default current_timestamp,
    referred_by int references customers (id)
);
create table products (
    id int primary key,
    name varchar(100) not null,
    price decimal(10, 2) not null,
    attributes json
);
create table orders (
    id int primary key,
    customer_id int not null references customers (id),
    placed_at datetime not null,
    shipped tinyint not null default 0,
    note text
);
create table order_lines (
    order_id int not null references orders (id),
    product_id int not null references products (id),
    quantity int not null default 1,
    primary key (order_id, product_id)
);
create table `Report Data` (
    Id int primary key,
    `order` text
);
create table visits (
    id int not null,
    note text
) partition by hash (id) partitions 2;
create view customer_totals (customer_id, name, total) as
    select c.id, c.name, 0 from customers c;
