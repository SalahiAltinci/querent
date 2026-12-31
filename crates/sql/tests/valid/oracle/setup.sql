create table CUSTOMERS (
    ID number(10) primary key,
    NAME varchar2(100) not null,
    EMAIL varchar2(200),
    CREATED_AT date default sysdate,
    MANAGER_ID number(10) references CUSTOMERS (ID)
);
create table PRODUCTS (
    ID number(10) primary key,
    NAME varchar2(100) not null,
    PRICE number(10, 2) not null,
    DATA clob
);
create table ORDERS (
    ID number(10) primary key,
    CUSTOMER_ID number(10) not null references CUSTOMERS (ID),
    PLACED_AT timestamp not null,
    SHIPPED number(1) default 0,
    NOTE varchar2(4000)
);
create table ORDER_LINES (
    ORDER_ID number(10) not null references ORDERS (ID),
    PRODUCT_ID number(10) not null references PRODUCTS (ID),
    QUANTITY number(5) not null,
    primary key (ORDER_ID, PRODUCT_ID)
);
create table "Mixed Case" (
    "Id" number(10) primary key,
    "date" date
);
create table VISITS (
    ID number(10) not null,
    NOTE varchar2(100)
) partition by range (ID) (partition P1 values less than (maxvalue));
create view CUSTOMER_TOTALS (CUSTOMER_ID, NAME, TOTAL) as
    select c.id, c.name, 0 from customers c;
create sequence ORDER_SEQ;
create sequence TICKET_SEQ;
