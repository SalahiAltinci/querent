//! The words that each database knows: keywords, and functions that only compute.
//!
//! PostgreSQL's keywords come from `pg_get_keywords()` of version 18, its functions from
//! `pg_proc`: those that aren't marked volatile, without internal ones and those that run SQL
//! from a text, plus some volatile ones that were looked at one by one. A test compares the list
//! with a running server. The words of the other databases come from their manuals.

use std::{collections::HashSet, sync::LazyLock};

use querent_core::DatabaseKind;

use crate::Dialect;

type Set = LazyLock<HashSet<&'static str>>;

macro_rules! sets {
    ($($name:ident = $($words:expr),+;)*) => {$(
        static $name: Set = LazyLock::new(|| {
            [$($words),+].into_iter().flat_map(str::split_whitespace).collect()
        });
    )*};
}

sets! {
    POSTGRES_RESERVED_SET = POSTGRES_RESERVED;
    POSTGRES_SPECIAL_SET = POSTGRES_SPECIAL;
    POSTGRES_KEYWORD_SET = POSTGRES_RESERVED, POSTGRES_SPECIAL, POSTGRES_PLAIN;
    POSTGRES_FUNCTION_SET = POSTGRES_FUNCTIONS;
    MYSQL_RESERVED_SET = MYSQL_RESERVED;
    MYSQL_KEYWORD_SET = MYSQL_RESERVED, MYSQL_PLAIN;
    MYSQL_FUNCTION_SET = MYSQL_FUNCTIONS;
    SQLITE_RESERVED_SET = SQLITE_RESERVED;
    SQLITE_KEYWORD_SET = SQLITE_RESERVED, SQLITE_PLAIN;
    SQLITE_FUNCTION_SET = SQLITE_FUNCTIONS;
    ORACLE_RESERVED_SET = ORACLE_RESERVED;
    ORACLE_KEYWORD_SET = ORACLE_RESERVED, ORACLE_PLAIN;
    ORACLE_FUNCTION_SET = ORACLE_FUNCTIONS;
    NEVER = "";
}

/// All of these expect words in lower case.
impl Dialect {
    /// Can't be the name of a table or column without quotes.
    pub(crate) fn is_reserved(self, word: &str) -> bool {
        let set = match self {
            Self::Postgres => &POSTGRES_RESERVED_SET,
            Self::Oracle => &ORACLE_RESERVED_SET,
            Self::Mysql => &MYSQL_RESERVED_SET,
            Self::Sqlite => &SQLITE_RESERVED_SET,
        };
        set.contains(word)
    }

    pub(crate) fn is_keyword(self, word: &str) -> bool {
        let set = match self {
            Self::Postgres => &POSTGRES_KEYWORD_SET,
            Self::Oracle => &ORACLE_KEYWORD_SET,
            Self::Mysql => &MYSQL_KEYWORD_SET,
            Self::Sqlite => &SQLITE_KEYWORD_SET,
        };
        set.contains(word)
    }

    /// Can be the name of a column, but also begins an expression of its own kind.
    pub(crate) fn is_special(self, word: &str) -> bool {
        let set = match self {
            Self::Postgres => &POSTGRES_SPECIAL_SET,
            _ => &NEVER,
        };
        set.contains(word)
    }

    /// Built in, and changes nothing, whatever its arguments are.
    pub(crate) fn only_computes(self, function: &str) -> bool {
        self.functions().contains(function)
    }

    pub(crate) fn functions(self) -> &'static HashSet<&'static str> {
        match self {
            Self::Postgres => &POSTGRES_FUNCTION_SET,
            Self::Oracle => &ORACLE_FUNCTION_SET,
            Self::Mysql => &MYSQL_FUNCTION_SET,
            Self::Sqlite => &SQLITE_FUNCTION_SET,
        }
    }

    /// The functions that people use most, the best first.
    pub(crate) fn common_functions(self) -> impl Iterator<Item = &'static str> {
        match self {
            Self::Postgres => POSTGRES_COMMON,
            Self::Oracle => ORACLE_COMMON,
            Self::Mysql => MYSQL_COMMON,
            Self::Sqlite => SQLITE_COMMON,
        }
        .split_whitespace()
    }

    /// Types to offer in `create table` and after `cast(x as`.
    pub(crate) fn common_types(self) -> impl Iterator<Item = &'static str> {
        match self {
            Self::Postgres => POSTGRES_TYPES,
            Self::Oracle => ORACLE_TYPES,
            Self::Mysql => MYSQL_TYPES,
            Self::Sqlite => SQLITE_TYPES,
        }
        .split_whitespace()
    }
}

/// Built-in functions that run what their arguments name, or look into tables that they name. They
/// only read by themselves, but the check of a domain or a view can call a function of somebody.
const REACHES: [(Dialect, &str); 2] = [
    (Dialect::Postgres, "pg_input_is_valid"),
    // `fn:collection("oradb:/SHOP/ORDERS")` in an XQuery reads a table or view, and a document
    // can name another one.
    (
        Dialect::Oracle,
        "extractvalue xmlcast xmlexists xmlparse xmlquery xmlroot xmlsequence xmlserialize
        xmltable xmltype",
    ),
];

impl Dialect {
    /// Whether this function can run something that stands only in the values of its arguments.
    pub(crate) fn reaches_further(self, word: &str) -> bool {
        let mut all = REACHES.iter().filter(|(dialect, _)| *dialect == self);
        all.any(|(_, words)| words.split_whitespace().any(|one| one == word))
    }
}

/// For a test that compares them with a server.
#[doc(hidden)]
pub fn functions_that_compute(kind: DatabaseKind) -> Vec<&'static str> {
    let list = match Dialect::of(kind) {
        Some(Dialect::Postgres) => POSTGRES_FUNCTIONS,
        Some(Dialect::Mysql) => MYSQL_FUNCTIONS,
        Some(Dialect::Oracle) => ORACLE_FUNCTIONS,
        Some(Dialect::Sqlite) => SQLITE_FUNCTIONS,
        None => "",
    };
    list.split_whitespace().collect()
}

const POSTGRES_COMMON: &str = "\
    count sum min max avg coalesce now lower upper length substring trim round concat \
    string_agg array_agg jsonb_agg jsonb_build_object json_agg date_trunc extract to_char \
    to_date to_timestamp age row_number rank dense_rank lag lead first_value last_value \
    generate_series unnest greatest least nullif cast abs ceil floor replace split_part \
    regexp_replace exists gen_random_uuid random";
const ORACLE_COMMON: &str = "\
    count sum min max avg nvl nvl2 coalesce decode to_char to_date to_number to_timestamp \
    lower upper length substr instr trim round trunc listagg row_number rank dense_rank lag \
    lead first_value last_value greatest least nullif cast extract add_months months_between \
    last_day abs ceil floor mod replace regexp_replace regexp_substr regexp_like exists";
const MYSQL_COMMON: &str = "\
    count sum min max avg coalesce ifnull if now curdate lower upper length char_length \
    substring trim round concat concat_ws group_concat date date_format date_add date_sub \
    datediff timestampdiff extract str_to_date json_extract json_object json_arrayagg \
    row_number rank dense_rank lag lead first_value last_value greatest least nullif cast \
    convert abs ceil floor replace regexp_replace exists uuid rand";
const SQLITE_COMMON: &str = "\
    count sum min max avg total coalesce ifnull iif lower upper length substr trim round \
    group_concat date time datetime strftime julianday unixepoch printf replace instr abs \
    json_extract json_object json_group_array json_each row_number rank dense_rank lag lead \
    first_value last_value nullif cast typeof exists random";

const POSTGRES_TYPES: &str = "\
    integer bigint text boolean numeric timestamptz timestamp date uuid jsonb json varchar \
    smallint real time interval bytea char inet bigserial serial float8";
const ORACLE_TYPES: &str = "\
    number varchar2 date timestamp clob blob char nvarchar2 raw interval float integer \
    binary_double binary_float json";
const MYSQL_TYPES: &str = "\
    int bigint varchar text datetime timestamp date decimal tinyint boolean json char \
    smallint mediumint double float time year blob longtext mediumtext enum set binary \
    varbinary signed unsigned";
const SQLITE_TYPES: &str = "integer text real blob numeric";

const POSTGRES_RESERVED: &str = "\
    all analyse analyze and any array as asc asymmetric authorization binary both case
    cast check collate collation column concurrently constraint create cross
    current_catalog current_date current_role current_schema current_time
    current_timestamp current_user default deferrable desc distinct do else end except
    false fetch for foreign freeze from full grant group having ilike in initially inner
    intersect into is isnull join lateral leading left like limit localtime localtimestamp
    natural not notnull null offset on only or order outer overlaps placing primary
    references returning right select session_user similar some symmetric system_user
    table tablesample then to trailing true union unique user using variadic verbose when
    where window with";

const POSTGRES_SPECIAL: &str = "\
    between bigint bit boolean char character coalesce dec decimal exists extract float
    greatest grouping inout int integer interval json json_array json_arrayagg json_exists
    json_object json_objectagg json_query json_scalar json_serialize json_table json_value
    least merge_action national nchar none normalize nullif numeric out overlay position
    precision real row setof smallint substring time timestamp treat trim values varchar
    xmlattributes xmlconcat xmlelement xmlexists xmlforest xmlnamespaces xmlparse xmlpi
    xmlroot xmlserialize xmltable";

const POSTGRES_PLAIN: &str = "\
    abort absent absolute access action add admin after aggregate also alter always
    asensitive assertion assignment at atomic attach attribute backward before begin
    breadth by cache call called cascade cascaded catalog chain characteristics checkpoint
    class close cluster columns comment comments commit committed compression conditional
    configuration conflict connection constraints content continue conversion copy cost
    csv cube current cursor cycle data database day deallocate declare defaults deferred
    definer delete delimiter delimiters depends depth detach dictionary disable discard
    document domain double drop each empty enable encoding encrypted enforced enum error
    escape event exclude excluding exclusive execute explain expression extension external
    family filter finalize first following force format forward function functions
    generated global granted groups handler header hold hour identity if immediate
    immutable implicit import include including increment indent index indexes inherit
    inherits inline input insensitive insert instead invoker isolation keep key keys label
    language large last leakproof level listen load local location lock locked logged
    mapping match matched materialized maxvalue merge method minute minvalue mode month
    move name names nested new next nfc nfd nfkc nfkd no normalized nothing notify nowait
    nulls object objects of off oids old omit operator option options ordinality others
    over overriding owned owner parallel parameter parser partial partition passing
    password path period plan plans policy preceding prepare prepared preserve prior
    privileges procedural procedure procedures program publication quote quotes range read
    reassign recursive ref referencing refresh reindex relative release rename repeatable
    replace replica reset restart restrict return returns revoke role rollback rollup
    routine routines rows rule savepoint scalar schema schemas scroll search second
    security sequence sequences serializable server session set sets share show simple
    skip snapshot source sql stable standalone start statement statistics stdin stdout
    storage stored strict string strip subscription support sysid system tables tablespace
    target temp template temporary text ties transaction transform trigger truncate
    trusted type types uescape unbounded uncommitted unconditional unencrypted unknown
    unlisten unlogged until update vacuum valid validate validator value varying version
    view views virtual volatile whitespace within without work wrapper write xml year yes
    zone";

const POSTGRES_FUNCTIONS: &str = "\
    abs acldefault aclexplode acos acosd acosh age any_value array_agg array_dims
    array_fill array_length array_lower array_ndims array_position array_positions
    array_remove array_replace array_reverse array_sample array_shuffle array_sort
    array_to_json array_to_string array_to_tsvector array_upper ascii asin asind asinh
    atan atan2 atan2d atand atanh avg bigint bit bit_and bit_count bit_length bit_or
    bit_xor bool bool_and bool_or boolean bpchar btrim bytea cardinality casefold cast
    cbrt ceil ceiling char char_length character character_length chr clock_timestamp
    coalesce col_description concat concat_ws convert convert_from convert_to corr cos
    cosd cosh cot cotd count covar_pop covar_samp crc32 crc32c cume_dist current_database
    current_query current_schema current_schemas current_setting current_user currval date
    date_add date_bin date_part date_subtract date_trunc datemultirange daterange dec
    decimal decode degrees dense_rank div double encode enum_first enum_last enum_range
    every exp extract factorial first_value float float4 float8 floor format format_type
    gcd gen_random_uuid generate_series generate_subscripts get_bit get_byte
    get_current_ts_config greatest grouping has_any_column_privilege has_column_privilege
    has_database_privilege has_foreign_data_wrapper_privilege has_function_privilege
    has_language_privilege has_schema_privilege has_sequence_privilege
    has_server_privilege has_table_privilege has_tablespace_privilege has_type_privilege
    icu_unicode_version initcap int int2 int4 int4multirange int4range int8 int8multirange
    int8range integer interval is_normalized isfinite json_agg json_agg_strict json_array
    json_array_elements json_array_elements_text json_array_length json_arrayagg
    json_build_array json_build_object json_each json_each_text json_exists json_object
    json_object_agg json_object_agg_strict json_object_agg_unique
    json_object_agg_unique_strict json_object_keys json_objectagg json_populate_record
    json_populate_recordset json_query json_scalar json_serialize json_strip_nulls
    json_table json_to_record json_to_recordset json_to_tsvector json_typeof json_value
    jsonb_agg jsonb_agg_strict jsonb_array_elements jsonb_array_elements_text
    jsonb_array_length jsonb_build_array jsonb_build_object jsonb_each jsonb_each_text
    jsonb_insert jsonb_object jsonb_object_agg jsonb_object_agg_strict
    jsonb_object_agg_unique jsonb_object_agg_unique_strict jsonb_object_keys
    jsonb_path_exists jsonb_path_exists_tz jsonb_path_match jsonb_path_match_tz
    jsonb_path_query jsonb_path_query_array jsonb_path_query_array_tz
    jsonb_path_query_first jsonb_path_query_first_tz jsonb_path_query_tz
    jsonb_populate_record jsonb_populate_record_valid jsonb_populate_recordset
    jsonb_pretty jsonb_set jsonb_set_lax jsonb_strip_nulls jsonb_to_record
    jsonb_to_recordset jsonb_to_tsvector jsonb_typeof justify_days justify_hours
    justify_interval lag last_value lastval lcm lead least left length ln log log10
    lower lower_inc lower_inf lpad ltrim make_date make_interval make_time make_timestamp
    make_timestamptz max md5 min min_scale mod mode multirange normalize now nth_value
    ntile nullif num_nonnulls num_nulls numeric nummultirange numrange obj_description
    octet_length overlaps overlay parse_ident percent_rank percentile_cont percentile_disc
    pg_backend_pid pg_basetype pg_blocking_pids pg_char_to_encoding pg_client_encoding
    pg_collation_for pg_collation_is_visible pg_column_compression pg_column_is_updatable
    pg_column_size pg_column_toast_chunk_id pg_conversion_is_visible pg_current_snapshot
    pg_current_wal_flush_lsn pg_current_wal_insert_lsn pg_current_wal_lsn
    pg_current_xact_id_if_assigned pg_database_size pg_encoding_max_length
    pg_encoding_to_char pg_function_is_visible pg_get_acl pg_get_constraintdef pg_get_expr
    pg_get_function_arg_default pg_get_function_arguments
    pg_get_function_identity_arguments pg_get_function_result pg_get_function_sqlbody
    pg_get_functiondef pg_get_indexdef pg_get_keywords pg_get_partition_constraintdef
    pg_get_partkeydef pg_get_replica_identity_index pg_get_ruledef pg_get_serial_sequence
    pg_get_statisticsobjdef pg_get_statisticsobjdef_columns
    pg_get_statisticsobjdef_expressions pg_get_triggerdef pg_get_userbyid pg_get_viewdef
    pg_has_role pg_identify_object pg_index_column_has_property pg_index_has_property
    pg_indexam_has_property pg_indexam_progress_phasename pg_indexes_size
    pg_input_is_valid pg_is_in_recovery pg_is_other_temp_schema pg_is_wal_replay_paused
    pg_last_wal_receive_lsn pg_last_wal_replay_lsn pg_last_xact_replay_timestamp
    pg_lock_status pg_my_temp_schema pg_opclass_is_visible pg_operator_is_visible
    pg_opfamily_is_visible pg_partition_ancestors pg_partition_root pg_partition_tree
    pg_postmaster_start_time pg_relation_filenode pg_relation_filepath
    pg_relation_is_updatable pg_relation_size pg_sequence_last_value
    pg_sequence_parameters pg_size_bytes pg_size_pretty pg_sleep pg_sleep_for
    pg_sleep_until pg_snapshot_xip pg_snapshot_xmax pg_snapshot_xmin pg_stat_get_activity
    pg_stat_get_backend_activity pg_stat_get_backend_pid pg_stat_get_dead_tuples
    pg_stat_get_live_tuples pg_stat_get_progress_info pg_stat_get_snapshot_timestamp
    pg_stat_get_wal_senders pg_table_is_visible pg_table_size pg_tablespace_location
    pg_tablespace_size pg_total_relation_size pg_trigger_depth pg_ts_config_is_visible
    pg_ts_dict_is_visible pg_ts_parser_is_visible pg_ts_template_is_visible
    pg_type_is_visible pg_typeof pg_visible_in_snapshot pg_wal_lsn_diff pg_walfile_name
    pg_walfile_name_offset phraseto_tsquery pi plainto_tsquery position pow power
    quote_ident quote_literal quote_nullable radians random random_normal range_agg
    range_intersect_agg rank real regexp_count regexp_instr regexp_like regexp_match
    regexp_matches regexp_replace regexp_split_to_array regexp_split_to_table
    regexp_substr regr_avgx regr_avgy regr_count regr_intercept regr_r2 regr_slope
    regr_sxx regr_sxy regr_syy repeat replace reverse right round row_number row_to_json
    rpad rtrim scale session_user set_bit set_byte setweight sha224 sha256 sha384 sha512
    shobj_description sign sin sind sinh smallint split_part sqrt starts_with
    statement_timestamp stddev stddev_pop stddev_samp string_agg string_to_array
    string_to_table strip strpos substr substring sum system_user tan tand tanh text time
    timeofday timestamp timestamptz timetz timezone to_ascii to_bin to_char to_date to_hex
    to_json to_jsonb to_number to_oct to_regclass to_regcollation to_regnamespace
    to_regoper to_regoperator to_regproc to_regprocedure to_regrole to_regtype
    to_regtypemod to_timestamp to_tsquery to_tsvector transaction_timestamp translate
    treat trim trim_array trim_scale trunc ts_delete ts_filter ts_headline ts_rank
    ts_rank_cd tsmultirange tsrange tstzmultirange tstzrange tsvector_to_array
    txid_current_if_assigned txid_current_snapshot txid_snapshot_xip txid_snapshot_xmax
    txid_snapshot_xmin txid_visible_in_snapshot unicode_assigned unicode_version unistr
    unnest upper upper_inc upper_inf uuid_extract_timestamp uuid_extract_version uuidv4
    uuidv7 var_pop var_samp varbit varchar variance version websearch_to_tsquery
    width_bucket xml xml_is_well_formed xml_is_well_formed_content
    xml_is_well_formed_document xmlagg xmlcomment xmlconcat xmlelement xmlexists xmlforest
    xmlparse xmlpi xmlroot xmlserialize xmltable xmltext xpath xpath_exists";
const MYSQL_RESERVED: &str = "\
    accessible add all alter analyze and as asc asensitive before between bigint binary blob
    both by call cascade case change char character check collate column condition constraint
    continue convert create cross cube cume_dist current_date current_time current_timestamp
    current_user cursor database databases day_hour day_microsecond day_minute day_second dec
    decimal declare default delayed delete dense_rank desc describe deterministic distinct
    distinctrow div double drop dual each else elseif empty enclosed escaped except exists exit
    explain false fetch first_value float float4 float8 for force foreign from fulltext function
    generated get grant group grouping groups having high_priority hour_microsecond hour_minute
    hour_second if ignore in index infile inner inout insensitive insert int int1 int2 int3 int4
    int8 integer intersect interval into io_after_gtids io_before_gtids is iterate join
    json_table key keys kill lag last_value lateral lead leading leave left like limit linear
    lines load localtime localtimestamp lock long longblob longtext loop low_priority manual
    master_bind master_ssl_verify_server_cert match maxvalue mediumblob mediumint mediumtext
    middleint minute_microsecond minute_second mod modifies natural not no_write_to_binlog
    nth_value ntile null numeric of on optimize optimizer_costs option optionally or order out
    outer outfile over parallel partition percent_rank precision primary procedure purge qualify
    range rank read reads read_write real recursive references regexp release rename repeat
    replace require resignal restrict return revoke right rlike row rows row_number schema
    schemas second_microsecond select sensitive separator set show signal smallint spatial
    specific sql sqlexception sqlstate sqlwarning sql_big_result sql_calc_found_rows
    sql_small_result ssl starting stored straight_join system table tablesample terminated then
    tinyblob tinyint tinytext to trailing trigger true undo union unique unlock unsigned update
    usage use using utc_date utc_time utc_timestamp values varbinary varchar varcharacter varying
    virtual when where while window with write xor year_month zerofill";

const MYSQL_PLAIN: &str = "\
    account action active admin after against aggregate algorithm always any array ascii assign_gtids_to_anonymous_transactions
    at attribute authentication auto auto_increment autoextend_size avg avg_row_length backup
    begin bernoulli binlog bit block bool boolean btree buckets bulk byte cache cascaded
    catalog_name chain challenge_response changed channel charset checksum cipher class_origin
    client clone close coalesce code collation columns column_format column_name comment commit
    committed compact completion component compressed compression concurrent connection
    consistent constraint_catalog constraint_name constraint_schema contains context cpu current
    cursor_name data datafile date datetime day deallocate default_auth definer definition
    delay_key_write description diagnostics directory disable discard disk do dumpfile duplicate
    dynamic enable encryption end ends enforced engine engines engine_attribute enum error errors
    escape event events every exchange exclude execute expansion expire export extended
    extent_size factor failed_login_attempts fast faults fields file file_block_size filter
    finish first fixed flush following follows format found full general generate geomcollection
    geometry geometrycollection get_format get_master_public_key get_source_public_key global
    grants group_replication gtids gtid_only handler hash help histogram history host hosts hour
    identified ignore_server_ids import inactive indexes initial initial_size initiate
    insert_method install instance invisible invoker io io_thread ipc isolation issuer json
    json_value key_block_size keyring language last leaves less level linestring list locked
    locks log logfile logs master max_connections_per_hour max_queries_per_hour max_rows max_size
    max_updates_per_hour max_user_connections medium member memory merge message_text
    microsecond migrate minute min_rows mode modify month multilinestring multipoint multipolygon
    mutex mysql_errno name names national nchar ndb ndbcluster nested never new next no nodegroup
    none nowait no_wait nulls number nvarchar off offset oj old one only open optional options
    ordinality organization others owner pack_keys page parser parse_tree partial partitioning
    partitions password password_lock_time path persist persist_only phase plugin plugins
    plugin_dir point polygon port precedes preceding prepare preserve prev privileges
    privilege_checks_user process processlist profile profiles proxy quarter query quick random
    read_only rebuild recover redo_buffer_size redundant reference registration relay relaylog
    relay_log_file relay_log_pos relay_thread reload remove reorganize repair repeatable replica
    replicas replicate_do_db replication require_row_format reset resource respect restart
    restore resume retain returned_sqlstate returning reuse reverse role rollback rollup rotate
    routine row_count row_format rtree s3 savepoint schedule schema_name second secondary
    secondary_engine secondary_load secondary_unload security serial serializable server session
    share shutdown signed simple skip slave slow snapshot socket some soname sounds source srid
    sql_after_gtids sql_before_gtids sql_buffer_result sql_no_cache sql_thread sql_tsi_day
    sql_tsi_hour sql_tsi_minute sql_tsi_month sql_tsi_quarter sql_tsi_second sql_tsi_week
    sql_tsi_year stacked start starts stats_auto_recalc stats_persistent stats_sample_pages
    status stop storage stream string subclass_origin subject subpartition subpartitions super
    suspend swaps switches tables tablespace table_checksum table_name temporary temptable text
    than thread_priority ties time timestamp timestampadd timestampdiff tls transaction triggers
    truncate type types unbounded uncommitted undefined undofile undo_buffer_size unicode
    uninstall unknown unregister until upgrade url user user_resources use_frm validation value
    variables vcpu view visible wait warnings week weight_string without work wrapper x509 xa xid
    xml year zone";

/// Without functions that take locks, wait for other servers, or change the session.
const MYSQL_FUNCTIONS: &str = "\
    abs acos adddate addtime aes_decrypt aes_encrypt any_value ascii asin atan atan2 avg bin
    bin_to_uuid bit_and bit_count bit_length bit_or bit_xor cast ceil ceiling char char_length
    character_length charset coalesce coercibility collation compress concat concat_ws
    connection_id conv convert convert_tz cos cot count crc32 cume_dist curdate current_date
    current_role current_time current_timestamp current_user curtime database date date_add
    date_format date_sub datediff day dayname dayofmonth dayofweek dayofyear decimal default
    degrees dense_rank elt exp export_set extract extractvalue field find_in_set first_value
    floor format format_bytes format_pico_time found_rows from_base64 from_days from_unixtime
    geomfromtext get_format greatest group_concat grouping hex hour if ifnull inet6_aton
    inet6_ntoa inet_aton inet_ntoa insert instr interval is_ipv4 is_ipv4_compat is_ipv4_mapped
    is_ipv6 is_uuid isnull json_array json_array_append json_array_insert json_arrayagg
    json_contains json_contains_path json_depth json_extract json_insert json_keys json_length
    json_merge_patch json_merge_preserve json_object json_objectagg json_overlaps json_pretty
    json_quote json_remove json_replace json_schema_valid json_schema_validation_report
    json_search json_set json_storage_free json_storage_size json_table json_type json_unquote
    json_valid json_value lag last_day last_value lcase lead least left length ln localtime
    localtimestamp locate log log10 log2 lower lpad ltrim make_set makedate maketime max md5
    microsecond mid min minute mod month monthname now nth_value ntile nullif oct octet_length
    ord percent_rank period_add period_diff pi point position pow power quarter quote radians
    rand random_bytes rank regexp_instr regexp_like regexp_replace regexp_substr repeat replace
    reverse right round row_count row_number rpad rtrim schema sec_to_time second session_user
    sha sha1 sha2 sign sin soundex space sqrt st_area st_asgeojson st_astext st_contains
    st_distance st_distance_sphere st_geomfromtext st_intersects st_within st_x st_y std stddev
    stddev_pop stddev_samp str_to_date strcmp subdate substr substring substring_index subtime
    sum sysdate system_user tan time time_format time_to_sec timediff timestamp timestampadd
    timestampdiff to_base64 to_days to_seconds trim truncate ucase uncompress
    uncompressed_length unhex unix_timestamp updatexml upper user utc_date utc_time
    utc_timestamp uuid uuid_short uuid_to_bin validate_password_strength values var_pop var_samp
    variance version week weekday weekofyear weight_string year yearweek";

/// Can't be a name. SQLite takes the other keywords as names where the grammar allows it.
const SQLITE_RESERVED: &str = "\
    add all alter and as autoincrement between case check collate commit constraint create
    default deferrable delete distinct drop else escape exists foreign from group having in
    index insert into is isnull join limit not nothing notnull null on or order primary
    references returning select set table then to transaction union unique update using values
    when where except intersect cross full inner left natural outer right window over filter
    indexed";

const SQLITE_PLAIN: &str = "\
    abort action after always analyze asc attach before begin by cascade cast column conflict
    current current_date current_time current_timestamp database deferred desc detach do each
    end exclude exclusive explain fail first following for generated glob groups if ignore
    immediate initially instead key last like match materialized no nulls of offset others
    partition plan pragma preceding query raise range recursive regexp reindex release rename
    replace restrict rollback row rows savepoint temp temporary ties trigger unbounded vacuum
    view virtual with without strict stored rowid true false within";

const SQLITE_FUNCTIONS: &str = "\
    abs acos acosh asin asinh atan atan2 atanh avg bm25 cast ceil ceiling changes char coalesce
    concat concat_ws cos cosh count cume_dist current_date current_time current_timestamp date
    datetime degrees dense_rank exp first_value floor format generate_series glob group_concat
    hex highlight ifnull iif instr json json_array json_array_insert json_array_length json_each
    json_error_position json_extract json_group_array json_group_object json_insert json_object
    json_patch json_pretty json_quote json_remove json_replace json_set json_tree json_type
    json_valid jsonb jsonb_array jsonb_array_insert jsonb_extract jsonb_group_array
    jsonb_group_object jsonb_insert jsonb_object jsonb_patch jsonb_remove jsonb_replace
    jsonb_set julianday lag last_insert_rowid last_value lead length like likelihood likely ln
    log log10 log2 lower ltrim max median min mod nth_value ntile nullif octet_length percent_rank
    percentile percentile_cont percentile_disc pi pow power pragma_collation_list
    pragma_compile_options pragma_database_list pragma_foreign_key_check pragma_foreign_key_list
    pragma_function_list pragma_index_info pragma_index_list pragma_index_xinfo
    pragma_module_list pragma_pragma_list pragma_table_info pragma_table_list
    pragma_table_xinfo printf quote radians random randomblob rank replace round row_number
    rtrim sign sin sinh snippet soundex sqlite_compileoption_get sqlite_compileoption_used
    sqlite_source_id sqlite_version sqrt strftime string_agg substr substring subtype sum tan
    tanh time timediff total total_changes trim trunc typeof unhex unicode unistr unistr_quote
    unixepoch unlikely upper zeroblob if";

const ORACLE_RESERVED: &str = "\
    access add all alter and any as asc audit between by char check cluster column comment
    compress connect create current date decimal default delete desc distinct drop else exclusive
    exists file float for from grant group having identified immediate in increment index initial
    insert integer intersect into is level like lock long maxextents minus mlslabel mode modify
    noaudit nocompress not nowait null number of offline on online option or order pctfree prior
    public raw rename resource revoke row rowid rownum rows select session set share size
    smallint start successful synonym sysdate table then to trigger uid union unique update user
    validate values varchar varchar2 view whenever where with";

/// Not complete: Oracle has more than two thousand. Nothing is marked because a word is missing.
const ORACLE_PLAIN: &str = "\
    absent after always apply array at authid automatic avg base64 before begin between binary
    binary_double binary_float blob body both breadth bulk byte cache cascade case cast char_cs
    chartorowid clob collate collect columns commit condition conditional connect_by_iscycle
    connect_by_isleaf connect_by_root constraint content cross cube current_date
    current_timestamp current_schema cursor cycle database day dbtimezone declare decrement
    dense_rank depth deterministic dimension document empty encoding end entityescaping error
    errors escape evalname except exclude execute exit extract false fetch final first flashback
    following force format full function generated global groups grouping hour identity if ignore
    including indent inner instead interval invisible iterate join json json_array json_object
    json_query json_table json_value keep key keys lag language last lateral lead leading left
    like2 like4 likec limit listagg local localtimestamp log logging lower main match_recognize
    matched materialized maxvalue measures member merge minute minvalue missing model month
    multiset name nan nested nchar_cs next no nocache nocycle noorder nologging nowait nulls
    nvarchar2 object of offset only ora_rowscn order ordinality others out outer over overflow
    overlaps package partition pass passing path pattern percent pivot preceding precision pretty
    procedure query range raw read recursive ref references reference reject respect return
    returning rollup rollback row_number rows rule sample savepoint scalar scn search second seed
    segment self sequence sequential sets siblings single skip some specification standalone
    storage strict submultiset subpartition subset sum sys_guid systimestamp tablesample
    tablespace temporary ties time timestamp timezone_abbr timezone_hour timezone_minute
    timezone_region timestamp trailing transaction treat trim true truncate type unbounded
    unconditional unlimited unpivot until updated upper upsert use using validate value varray
    varying version versions virtual visible wait wellformed when window within without work
    wrapper xmlagg xmlattributes xmlcast xmlelement xmlforest xmlnamespaces xmlparse xmlpi
    xmlquery xmlroot xmlserialize xmltable year yes zone";

const ORACLE_FUNCTIONS: &str = "\
    abs acos add_months any_value approx_count_distinct ascii asciistr asin atan atan2 avg
    bin_to_num bitand cardinality cast ceil chr coalesce collect compose concat
    connect_by_root convert corr cos cosh count covar_pop covar_samp cume_dist current_date
    current_timestamp cursor date decode decompose dense_rank dump empty_blob empty_clob exp
    extract extractvalue first_value floor from_tz greatest group_id grouping grouping_id
    hextoraw initcap instr instrb interval json_array json_arrayagg json_exists json_object
    json_objectagg json_query json_scalar json_serialize json_table json_value lag last_day
    last_value lead least length lengthb listagg ln lnnvl localtimestamp log lower lpad ltrim
    max median min mod months_between nanvl nchr new_time next_day nls_initcap nls_lower
    nls_upper nlssort nth_value ntile nullif number numtodsinterval numtoyminterval nvl nvl2
    ora_hash percent_rank percentile_cont percentile_disc power rank ratio_to_report rawtohex
    rawtonhex regexp_count regexp_instr regexp_like regexp_replace regexp_substr regr_count
    regr_intercept regr_r2 regr_slope remainder replace round row_number rowidtochar rpad rtrim
    sessiontimezone sign sin sinh soundex sqrt standard_hash stddev stddev_pop stddev_samp
    substr substrb sum sys_connect_by_path sys_context sys_extract_utc sys_guid sysdate
    systimestamp tan tanh timestamp to_binary_double to_binary_float to_blob to_char to_clob
    to_date to_dsinterval to_multi_byte to_nchar to_nclob to_number to_single_byte to_timestamp
    to_timestamp_tz to_yminterval translate treat trim trunc tz_offset unistr upper
    validate_conversion var_pop var_samp variance vsize width_bucket xmlagg xmlattributes
    xmlcast xmlcdata xmlcolattval xmlcomment xmlconcat xmlelement xmlexists xmlforest
    xmlnamespaces xmlparse xmlpi xmlquery xmlroot xmlsequence xmlserialize xmltable xmltype
    varchar2 char raw userenv";

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::live;

    fn sorted<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut words: Vec<String> = words.into_iter().map(str::to_owned).collect();
        words.sort_unstable();
        words
    }

    /// Whoever calls one of these functions can still be sure to read only.
    #[tokio::test]
    #[ignore = "needs scripts/test-db.sh up"]
    async fn postgres_agrees_with_the_lists() {
        let mut session = live::connect("querent").await;
        for (kinds, list) in [
            ("R', 'T", POSTGRES_RESERVED),
            ("C", POSTGRES_SPECIAL),
            ("U", POSTGRES_PLAIN),
        ] {
            let query = format!("select word from pg_get_keywords() where catcode in ('{kinds}')");
            let rows = live::rows(&mut *session, &query).await.unwrap();
            let words = sorted(rows.iter().map(|row| row[0].as_str()));
            assert_eq!(words, sorted(list.split_whitespace()), "{kinds}");
        }

        for name in crate::strict::common_types(Dialect::Postgres) {
            let query = format!("select coalesce(to_regtype('{name}')::oid < 16384, false)::text");
            let rows = live::rows(&mut *session, &query).await.unwrap();
            assert_eq!(rows[0][0], "true", "{name}");
        }

        let query =
            format!(
            "select name, coalesce(bool_or(provolatile = 'v'), false)::text, count(proname)::text
            from regexp_split_to_table('{}', ' +') name
            left join pg_proc on proname = name and pronamespace = 'pg_catalog'::regnamespace
            group by name order by name collate \"C\"",
            POSTGRES_FUNCTIONS.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        let rows = live::rows(&mut *session, &query).await.unwrap();
        session.close().await;
        let mut volatile = Vec::new();
        let mut unknown = Vec::new();
        for row in rows {
            if row[1] == "true" {
                volatile.push(row[0].clone());
            } else if row[2] == "0" {
                unknown.push(row[0].clone());
            }
        }
        // Volatile because their result changes, not because they change something.
        let known = "\
            array_sample array_shuffle clock_timestamp current_query currval gen_random_uuid \
            lastval pg_blocking_pids pg_current_wal_flush_lsn pg_current_wal_insert_lsn \
            pg_current_wal_lsn pg_database_size pg_indexes_size pg_is_in_recovery \
            pg_is_wal_replay_paused pg_last_wal_receive_lsn pg_last_wal_replay_lsn \
            pg_last_xact_replay_timestamp pg_lock_status pg_partition_ancestors \
            pg_partition_tree pg_relation_size pg_sequence_last_value pg_sleep pg_sleep_for \
            pg_sleep_until pg_table_size pg_tablespace_size pg_total_relation_size random \
            random_normal timeofday uuidv4 uuidv7";
        assert_eq!(volatile, sorted(known.split_whitespace()));
        // Types and parts of the grammar.
        let known = "\
            bigint boolean cast character coalesce dec decimal double float greatest \
            grouping int integer json_array json_arrayagg json_exists json_objectagg \
            json_query json_scalar json_serialize json_table json_value least nullif real \
            smallint treat trim xmlconcat xmlelement xmlforest xmlparse xmlpi xmlroot \
            xmlserialize xmltable";
        assert_eq!(unknown, sorted(known.split_whitespace()));
    }
}
