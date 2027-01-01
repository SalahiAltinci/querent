//! The signed-in server: one request after the other, the questions of the driver itself, and
//! the parts of values that don't come along with a row.
//!
//! The driver's own statements must not be led astray by objects that somebody has planted. In
//! PL/SQL, even `sys.dbms_output` is first looked up in the current schema, where a package can
//! have the name `SYS`. So the current schema is `SYS` for all of them, and goes back to that of
//! the caller with the next statement.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use querent_core::{Cell, Error, ErrorKind, Notice, Row};

use crate::{
    buffer::Writer,
    call::{self, Answer, Bind, Done, Execute, Form, Message},
    column::{Column, Travel},
    connect::Connected,
    error::{self, NO_MORE_ROWS, notice},
    object::{self, Part, Shape, Text, TypeId, TypeName, Types},
    value::{Large, Time, Value, Zoned},
    wire::Wire,
};

/// The driver's own work happens here.
const SYS: &str = "SYS";
/// Rows to get at a time for the driver's own questions.
const OWN_ROWS: u32 = 1000;
/// The longest text in an answer to the driver itself, in characters.
const OWN_LONGEST: usize = 16 * 1024 * 1024;
/// More of a value in one go would only make the server slow to react.
const PIECE: u64 = 1024 * 1024;
/// Values to ask for in one statement.
const MOST_BINDS: usize = 100;
/// Rows of a cursor inside of a row.
const NESTED_ROWS: u32 = 100;
/// More than this in one answer is wrong, and would only fill the memory. In bytes.
pub const MOST_IN_MEMORY: usize = 512 * 1024 * 1024;
/// Offsets of time zones to remember.
const MOST_OFFSETS: usize = 10_000;

/// Whose names count in a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    Caller,
    Driver,
}

/// A region, or nothing for the zone of the session, and a quarter of an hour.
type Moment = (Option<[u8; 2]>, Time);

pub struct Server {
    pub wire: Wire,
    pub version: [u32; 5],
    pub in_transaction: bool,
    /// Nothing that the caller sends may write.
    pub reads_only: bool,
    /// The caller has already got something from the statement that is running.
    pub has_answered: bool,
    /// What the caller should hear of at the next opportunity.
    pub notices: Vec<Notice>,
    /// The current schema as the caller sees it.
    pub schema: String,
    /// The current schema right now. Empty when it isn't known.
    schema_now: String,
    /// The request that is running also changes the current schema.
    switches: bool,
    cursors: Vec<u16>,
    lobs: HashSet<Vec<u8>>,
    types: Types,
    /// Minutes east of UTC and the name of the zone.
    offsets: HashMap<Moment, (i32, String)>,
    /// Of the database, in seconds.
    zone: i32,
    /// Those outside of ASCII that a database without Unicode has shown to know.
    pub stored_characters: HashSet<char>,
}

/// All of the answer to a question of the driver.
pub type Rows = Vec<Vec<Option<String>>>;

impl Server {
    pub fn new(connected: Connected) -> Self {
        Self {
            wire: connected.wire,
            version: connected.version,
            in_transaction: false,
            reads_only: false,
            has_answered: false,
            notices: connected.notices,
            schema: String::new(),
            schema_now: String::new(),
            switches: false,
            cursors: Vec::new(),
            lobs: HashSet::new(),
            types: Types::default(),
            offsets: HashMap::new(),
            zone: connected.database_zone,
            stored_characters: HashSet::new(),
        }
    }

    /// Sends a request, and with it what can wait until there is one.
    pub async fn send(&mut self, whose: Whose, request: &Writer) -> Result<(), Error> {
        let fields = self.wire.fields;
        let mut body = Vec::new();
        if !self.cursors.is_empty() {
            body.extend(call::close_cursors(fields, &self.cursors));
            self.cursors.clear();
        }
        let schema = match whose {
            Whose::Caller => self.schema.as_str(),
            Whose::Driver => SYS,
        };
        self.switches = schema != self.schema_now && !schema.is_empty();
        if self.switches {
            body.extend(call::set_schema(fields, schema));
            schema.clone_into(&mut self.schema_now);
        }
        body.extend(&request.bytes);
        self.wire.send(&body).await
    }

    /// Call this with the last message of each answer.
    pub async fn end(&mut self, done: &Done) -> Result<(), Error> {
        self.in_transaction = done.in_transaction;
        // The server may have dropped the whole request, also what went in front of it.
        if self.switches && done.error.as_ref().is_some_and(error::is_cancelled) {
            self.forget_schema();
        }
        self.switches = false;
        if !self.wire.end_answer() {
            return Ok(());
        }
        // A request to cancel came too late. Something else has to fail with it, and as nobody
        // knows how much of that the server drops, nothing that matters may go along.
        let done = self.ping().await?;
        self.in_transaction = done.in_transaction;
        Ok(())
    }

    async fn ping(&mut self) -> Result<Done, Error> {
        self.wire.send(&call::ping(self.wire.fields).bytes).await?;
        let done = self.last(&mut Answer::default()).await?;
        self.wire.end_answer();
        Ok(done)
    }

    /// Lets the server free what it keeps for values that were read. If one of them is already
    /// gone, the whole request fails, so nothing else that matters may go with it. The cursor of
    /// the values has to be open still.
    pub async fn free_lobs(&mut self) -> Result<(), Error> {
        if self.lobs.is_empty() {
            return Ok(());
        }
        let lobs: Vec<_> = self.lobs.drain().collect();
        let fields = self.wire.fields;
        let mut body = call::free_lobs(fields, &lobs);
        body.extend(call::ping(fields).bytes);
        self.wire.send(&body).await?;
        let done = self.last(&mut Answer::default()).await?;
        self.end(&done).await
    }

    /// Skips to the end of an answer.
    async fn last(&mut self, answer: &mut Answer) -> Result<Done, Error> {
        loop {
            if let Message::Done(done) = answer.next(&mut self.wire).await? {
                return Ok(done);
            }
        }
    }

    pub fn close_later(&mut self, cursor: u16) {
        if cursor != 0 && !self.cursors.contains(&cursor) {
            self.cursors.push(cursor);
        }
    }

    /// Notes what the server keeps for a value that nobody wants.
    pub fn drop_value(&mut self, value: &Value) {
        match value {
            Value::Large(large) => self.free_later(large),
            Value::Cursor { id, .. } => self.close_later(*id),
            _ => {}
        }
    }

    pub fn free_later(&mut self, large: &Large) {
        if large.is_temporary() {
            self.lobs.insert(large.locator.clone());
        }
    }

    /// The current schema of the caller, which is also the one right now.
    pub fn is_in(&mut self, schema: &str) {
        schema.clone_into(&mut self.schema);
        schema.clone_into(&mut self.schema_now);
    }

    async fn failed(&mut self, done: &Done) -> Result<(), Error> {
        match &done.error {
            Some(error) if error.number != NO_MORE_ROWS => {
                Err(Box::pin(self.judge(error::plain(error))).await)
            }
            _ => Ok(()),
        }
    }

    /// Finds out what kind of error it is. The number alone says little, because a function of
    /// anybody can `raise` it.
    pub async fn judge(&mut self, mut error: Error) -> Error {
        let code = error.code.as_deref().unwrap_or_default();
        if code == error::CANCELLED && self.wire.is_cancel_wanted() {
            error.kind = ErrorKind::Cancelled;
        } else if error::READ_ONLY.contains(&code) && self.reads_only {
            error.kind = ErrorKind::ReadOnly;
        } else if error::LAST_WORDS.contains(&code) {
            // The answer to a request to cancel is a sign of life too.
            let lives = |done: Done| done.error.as_ref().is_none_or(error::is_cancelled);
            if self.ping().await.is_ok_and(lives) {
                return error;
            }
            self.wire.lost = true;
            error.kind = ErrorKind::Lost;
        } else if code == error::NO_SUCH_USER {
            return Box::pin(self.leave_missing_schema()).await.unwrap_or(error);
        }
        error
    }

    /// The current schema can be dropped, and then no statement would run any more, because each
    /// one begins with going back to it. Nothing says so but the error, which has other reasons
    /// too, and then nothing comes back.
    async fn leave_missing_schema(&mut self) -> Option<Error> {
        self.forget_schema();
        let sql = "select sys_context('userenv', 'session_user') from sys.dual \
                   where not exists (select 1 from sys.all_users where username = :1)";
        let schema = self.schema.clone();
        let rows = self.ask(sql, &[Bind::Text(&schema)]).await.ok()?;
        let own = rows.into_iter().flatten().flatten().next()?;
        let message = format!(
            "the current schema, {schema}, doesn't exist any more. The session is back in {own}, \
             the schema of its user"
        );
        self.schema = own;
        Some(Error::new(ErrorKind::Statement, message).code(error::NO_SUCH_USER))
    }

    /// The current schema may not be the one that it should be, so the next request sets it.
    pub fn forget_schema(&mut self) {
        self.schema_now.clear();
    }

    /// Sends a request that only succeeds or fails, and leaves the error in the answer.
    pub async fn try_simple(&mut self, whose: Whose, request: &Writer) -> Result<Done, Error> {
        self.send(whose, request).await?;
        let done = self.last(&mut Answer::default()).await?;
        self.end(&done).await?;
        Ok(done)
    }

    /// The first of these characters that comes back as another one.
    pub async fn first_not_stored(&mut self, characters: &str) -> Result<Option<char>, Error> {
        let sent: Vec<char> = characters.chars().collect();
        // Short enough for a text in any version.
        for part in sent.chunks(500) {
            let sent: String = part.iter().collect();
            let rows = self
                .ask("select :1 from sys.dual", &[Bind::Text(&sent)])
                .await?;
            let back = rows
                .into_iter()
                .flatten()
                .flatten()
                .next()
                .unwrap_or_default();
            if back != sent {
                let mut back = back.chars();
                return Ok(part.iter().copied().find(|c| back.next() != Some(*c)));
            }
        }
        Ok(None)
    }

    /// Sends a request that only succeeds or fails.
    pub async fn simple(&mut self, whose: Whose, request: &Writer) -> Result<Done, Error> {
        let done = self.try_simple(whose, request).await?;
        self.failed(&done).await?;
        Ok(done)
    }

    /// Runs a statement of the driver that isn't a query.
    pub async fn command(&mut self, whose: Whose, text: &str) -> Result<(), Error> {
        let request = call::execute(
            self.wire.fields,
            &Execute {
                text,
                form: Form::Other,
                rows: 0,
                only_describe: false,
                binds: &[],
            },
        );
        let done = self.simple(whose, &request).await?;
        self.close_later(done.cursor);
        Ok(())
    }

    /// Runs a block of PL/SQL of the driver, which returns its variables.
    pub async fn block(
        &mut self,
        whose: Whose,
        text: &str,
        binds: &[Bind<'_>],
    ) -> Result<Vec<Cell>, Error> {
        let request = call::execute(
            self.wire.fields,
            &Execute {
                text,
                form: Form::Block,
                rows: 0,
                only_describe: false,
                binds,
            },
        );
        self.send(whose, &request).await?;
        let mut answer = Answer {
            longest: usize::MAX,
            binds: binds.len(),
            ..Answer::default()
        };
        let mut values = Vec::new();
        loop {
            match answer.next(&mut self.wire).await? {
                Message::Row(row) => values = row,
                Message::Done(done) => {
                    self.end(&done).await?;
                    self.close_later(done.cursor);
                    self.failed(&done).await?;
                    break;
                }
                _ => {}
            }
        }
        let cells = values.into_iter().map(|value| match value {
            Value::Cell(cell) => cell,
            _ => Cell::Null,
        });
        Ok(cells.collect())
    }

    /// Asks a question of the driver.
    pub async fn ask(&mut self, text: &str, binds: &[Bind<'_>]) -> Result<Rows, Error> {
        let request = call::execute(
            self.wire.fields,
            &Execute {
                text,
                form: Form::Query,
                rows: OWN_ROWS,
                only_describe: false,
                binds,
            },
        );
        self.send(Whose::Driver, &request).await?;
        let (cursor, columns, rows) = self.rows(None, OWN_LONGEST, usize::MAX).await?;
        let rows = Box::pin(self.complete(rows, &columns, OWN_LONGEST)).await;
        let freed = self.free_lobs().await;
        self.close_later(cursor);
        freed?;
        let rows = rows?;
        let text = |cell| match cell {
            Cell::Null => None,
            Cell::Text(text) | Cell::Cut { start: text, .. } => Some(text),
        };
        let row = |row: Row| row.into_iter().map(text).collect();
        Ok(rows.into_iter().map(row).collect())
    }

    /// Reads all rows of a query that was sent, or of a cursor that is open already. Closing the
    /// cursor, whose number comes first, also closes those inside of its rows.
    async fn rows(
        &mut self,
        opened: Option<(u16, Vec<Column>)>,
        longest: usize,
        most: usize,
    ) -> Result<(u16, Vec<Column>, Vec<Vec<Value>>), Error> {
        let fields = self.wire.fields;
        let long = u32::try_from(longest).unwrap_or(u32::MAX);
        let mut answer = Answer {
            longest,
            ..Answer::default()
        };
        let mut define = false;
        let mut cursor = 0;
        if let Some((id, columns)) = opened {
            cursor = id;
            answer.columns = columns;
            define = prepare(&mut answer.columns);
            let request = if define {
                call::define(fields, id, &answer.columns, NESTED_ROWS + 1, long)
            } else {
                call::fetch(fields, id, NESTED_ROWS + 1)
            };
            define = false;
            self.send(Whose::Driver, &request).await?;
        }
        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut bytes = 0;
        loop {
            match answer.next(&mut self.wire).await? {
                Message::Columns(columns) => {
                    answer.columns = columns;
                    define = prepare(&mut answer.columns);
                }
                Message::Row(row) => {
                    let row = repeat(row, rows.last());
                    bytes += weight(&row);
                    if bytes > MOST_IN_MEMORY {
                        return Err(self.wire.broken("an answer of the server is too long"));
                    }
                    rows.push(row);
                }
                Message::Done(done) => {
                    self.end(&done).await?;
                    if done.cursor != 0 {
                        cursor = done.cursor;
                    }
                    if done.error.is_some() || rows.len() >= most {
                        if let Err(error) = self.failed(&done).await {
                            self.close_later(cursor);
                            return Err(error);
                        }
                        return Ok((cursor, answer.columns, rows));
                    }
                    if self.wire.is_cancel_wanted() {
                        self.close_later(cursor);
                        return Err(cancelled());
                    }
                    let request = if std::mem::take(&mut define) {
                        call::define(fields, cursor, &answer.columns, OWN_ROWS, long)
                    } else {
                        call::fetch(fields, cursor, OWN_ROWS)
                    };
                    self.send(Whose::Driver, &request).await?;
                }
                _ => {}
            }
        }
    }

    /// Turns values into cells. Asks the server for what is missing.
    pub async fn complete(
        &mut self,
        rows: Vec<Vec<Value>>,
        columns: &[Column],
        limit: usize,
    ) -> Result<Vec<Row>, Error> {
        self.find_offsets(&rows).await?;
        let mut done = Vec::with_capacity(rows.len());
        for row in rows {
            let mut cells = Row::with_capacity(row.len());
            for (value, column) in row.into_iter().zip(columns) {
                cells.push(self.cell(value, column, limit).await?);
            }
            done.push(cells);
        }
        Ok(done)
    }

    async fn cell(&mut self, value: Value, column: &Column, limit: usize) -> Result<Cell, Error> {
        match value {
            Value::Cell(cell) => Ok(cell),
            Value::Same => Ok(Cell::Null),
            Value::Zoned(zoned) => Ok(Cell::Text(self.zoned(&zoned))),
            Value::Large(large) => self.large(large, limit).await,
            Value::Object(image) => {
                let name = (column.type_schema.clone(), column.type_name.clone());
                self.learn_type(&name).await?;
                loop {
                    match object::text(&image, &name, &self.types, limit) {
                        Text::Known(Value::Cell(cell)) => return Ok(cell),
                        Text::Known(Value::Large(large)) => return self.large(large, limit).await,
                        // Each one is asked for only once, so this ends.
                        Text::Needs(id) => self.learn_name(id).await?,
                        // Such as a type that isn't visible to this user, or `anydata`.
                        Text::Known(_) | Text::Unknown => {
                            return Ok(Cell::Text(format!("({})", column.type_name)));
                        }
                    }
                }
            }
            Value::Cursor { id, columns } => Box::pin(self.nested(id, columns, limit)).await,
        }
    }

    /// The rows of a cursor inside of a row, such as `{<ID=1,NAME=a>,<ID=2,NAME=b>}`.
    async fn nested(&mut self, id: u16, columns: Vec<Column>, limit: usize) -> Result<Cell, Error> {
        // One more shows whether there are more.
        let most = NESTED_ROWS as usize;
        let (cursor, columns, mut rows) = self.rows(Some((id, columns)), limit, most + 1).await?;
        let more = if rows.len() > most { ",..." } else { "" };
        for row in rows.drain(rows.len().min(most)..) {
            row.iter().for_each(|value| self.drop_value(value));
        }
        let rows = self.complete(rows, &columns, limit).await;
        let freed = self.free_lobs().await;
        self.close_later(cursor);
        freed?;
        let rows = rows?;
        let rows: Vec<String> = rows
            .iter()
            .map(|row| {
                let cells = columns.iter().zip(row).map(|(column, cell)| {
                    format!("{}={}", column.name, cell.as_str().unwrap_or("NULL"))
                });
                format!("<{}>", cells.collect::<Vec<_>>().join(","))
            })
            .collect();
        Ok(Cell::text(&format!("{{{}{more}}}", rows.join(",")), limit))
    }

    /// Reads what is missing of a large value, up to the limit.
    pub async fn large(&mut self, mut large: Large, limit: usize) -> Result<Cell, Error> {
        let fields = self.wire.fields;
        self.free_later(&large);
        if large.length.is_none() {
            let request = call::lob_length(fields, &large.locator);
            let (_, length) = self.lob(&request, &large).await?;
            large.length = Some(length);
        }
        loop {
            let arrived = large.arrived();
            let count = large.missing(limit).min(PIECE);
            if count == 0 {
                return Ok(large.into_cell(limit));
            }
            let request = call::read_lob(fields, &large.locator, arrived + 1, count);
            let (piece, _) = self.lob(&request, &large).await?;
            if piece.is_empty() {
                // It has become shorter in the meantime.
                large.length = Some(arrived);
                return Ok(large.into_cell(limit));
            }
            large.start.extend(piece);
        }
    }

    async fn lob(&mut self, request: &Writer, large: &Large) -> Result<(Vec<u8>, u64), Error> {
        if self.wire.is_cancel_wanted() {
            return Err(cancelled());
        }
        self.send(Whose::Driver, request).await?;
        let mut answer = Answer {
            locator: large.locator.len(),
            ..Answer::default()
        };
        let (mut bytes, mut length) = (Vec::new(), 0);
        loop {
            match answer.next(&mut self.wire).await? {
                Message::Piece(piece) => bytes.extend(piece),
                Message::Length(new) => length = new,
                Message::Done(done) => {
                    self.end(&done).await?;
                    self.failed(&done).await?;
                    return Ok((bytes, length));
                }
                _ => {}
            }
        }
    }

    fn moment(&self, zoned: &Zoned) -> Moment {
        match zoned.region {
            Some(bytes) => (Some([bytes[11], bytes[12]]), zoned.time.quarter()),
            None => (None, zoned.time.shifted(-self.zone / 60).quarter()),
        }
    }

    fn zoned(&self, zoned: &Zoned) -> String {
        let time = match zoned.region {
            Some(_) => zoned.time,
            None => zoned.time.shifted(-self.zone / 60),
        };
        match self.offsets.get(&self.moment(zoned)) {
            Some((minutes, name)) if zoned.region.is_some() => {
                format!("{} {name}", time.with_offset(*minutes, zoned.digits))
            }
            Some((minutes, _)) => time.with_offset(*minutes, zoned.digits),
            None => time.with_offset(0, zoned.digits),
        }
    }

    /// Asks the server for the offsets of times whose zone has only a name.
    async fn find_offsets(&mut self, rows: &[Vec<Value>]) -> Result<(), Error> {
        let zoned = |value: &Value| match value {
            Value::Zoned(zoned) => Some(self.moment(zoned)),
            _ => None,
        };
        let moments: HashSet<Moment> = rows.iter().flatten().filter_map(zoned).collect();
        // The zone of the session can change with each statement.
        self.offsets.retain(|(region, _), _| region.is_some());
        if self.offsets.len() > MOST_OFFSETS {
            self.offsets.clear();
        }
        let unknown: Vec<Moment> = moments
            .into_iter()
            .filter(|moment| !self.offsets.contains_key(moment))
            .collect();
        for moments in unknown.chunks(MOST_BINDS) {
            let mut binds = Vec::new();
            let mut parts = Vec::new();
            for (region, time) in moments {
                let mut bytes = time.bytes();
                if let Some([high, low]) = region {
                    (bytes[11], bytes[12]) = (*high, *low);
                }
                binds.push(Bind::Time(bytes));
                let local = if region.is_some() { "" } else { " at local" };
                let number = binds.len();
                parts.push(format!("to_char(:{number}{local}, 'TZH:TZM TZR')"));
            }
            let text = format!("select {} from sys.dual", parts.join(", "));
            let answer = self.ask(&text, &binds).await?;
            let answer = answer.into_iter().next().unwrap_or_default();
            for (moment, offset) in moments.iter().zip(answer) {
                let offset = offset.as_deref().and_then(read_offset);
                self.offsets
                    .insert(*moment, offset.unwrap_or((0, "UTC".to_owned())));
            }
        }
        Ok(())
    }

    /// Looks up a type of which only the server's own name is known.
    async fn learn_name(&mut self, id: TypeId) -> Result<(), Error> {
        let digits: String = id.iter().map(|byte| format!("{byte:02X}")).collect();
        let rows = self
            .ask(
                "select owner, type_name from sys.all_types where type_oid = hextoraw(:1)",
                &[Bind::Text(&digits)],
            )
            .await?;
        let name = rows.into_iter().next().and_then(|row| {
            let [owner, name] = <[_; 2]>::try_from(row).ok()?;
            Some((owner?, name?))
        });
        if let Some(name) = &name {
            self.learn_type(name).await?;
        }
        self.types.names.insert(id, name);
        Ok(())
    }

    /// Looks up a type and the types of its attributes.
    async fn learn_type(&mut self, name: &TypeName) -> Result<(), Error> {
        let mut open = vec![name.clone()];
        while let Some(name) = open.pop() {
            if self.types.shapes.contains_key(&name) {
                continue;
            }
            let shape = self.shape(&name).await?;
            let parts = match &shape {
                Some(Shape::Object { parts, .. }) => &parts[..],
                Some(Shape::List(part)) => std::slice::from_ref(part),
                Some(Shape::Xml) | None => &[],
            };
            open.extend(parts.iter().filter_map(|part| match part {
                Part::Object(name) => Some(name.clone()),
                Part::Simple(..) => None,
            }));
            self.types.shapes.insert(name, shape.map(Arc::new));
        }
        Ok(())
    }

    /// Types can change, so they are only remembered for one statement.
    pub fn forget_types(&mut self) {
        self.types = Types::default();
    }

    async fn shape(&mut self, name: &TypeName) -> Result<Option<Shape>, Error> {
        let (owner, type_name) = (name.0.as_str(), name.1.as_str());
        if type_name == "XMLTYPE" && matches!(owner, "SYS" | "PUBLIC") {
            return Ok(Some(Shape::Xml));
        }
        let binds = [Bind::Text(owner), Bind::Text(type_name)];
        let part = |row: Vec<Option<String>>| {
            let [owner, name, modifier, _] = <[_; 4]>::try_from(row).ok()?;
            // A reference is only the address of another object.
            modifier
                .is_none()
                .then(|| Part::new(owner, &name.unwrap_or_default()))
        };
        let lists = self
            .ask(
                "select elem_type_owner, elem_type_name, elem_type_mod, null \
                 from sys.all_coll_types where owner = :1 and type_name = :2",
                &binds,
            )
            .await?;
        if let Some(row) = lists.into_iter().next() {
            return Ok(part(row).map(Shape::List));
        }
        let parts = self
            .ask(
                "select attr_type_owner, attr_type_name, attr_type_mod, final \
                 from sys.all_type_attrs join sys.all_types using (owner, type_name) \
                 where owner = :1 and type_name = :2 order by attr_no",
                &binds,
            )
            .await?;
        let Some(first) = parts.first() else {
            return Ok(None);
        };
        let is_final = first
            .last()
            .is_some_and(|last| last.as_deref() == Some("YES"));
        let parts: Option<Vec<Part>> = parts.into_iter().map(part).collect();
        Ok(parts.map(|parts| Shape::Object { parts, is_final }))
    }

    /// Rolls back, and gives up the connection when even that is impossible.
    pub async fn rollback(&mut self) {
        let request = call::rollback(self.wire.fields);
        for _ in 0..3 {
            if self.wire.lost || self.simple(Whose::Caller, &request).await.is_ok() {
                return;
            }
        }
        self.wire.lost = true;
    }

    pub async fn commit(&mut self) -> Result<(), Error> {
        let request = call::commit(self.wire.fields);
        self.simple(Whose::Caller, &request).await.map(|_| ())
    }

    pub async fn close(&mut self) {
        if self.wire.lost {
            return;
        }
        // Whoever signs off in the normal way commits what was open.
        if self.in_transaction {
            self.rollback().await;
        }
        let request = call::logoff(self.wire.fields);
        let _ = self.simple(Whose::Caller, &request).await;
        self.wire.hang_up().await;
    }

    pub fn warn(&mut self, message: impl Into<String>) {
        self.notices.push(notice("WARNING", message));
    }
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, "the statement was cancelled").code(error::CANCELLED)
}

/// Decides how the values should travel. True when the server has to be told.
pub fn prepare(columns: &mut [Column]) -> bool {
    let mut tell = false;
    for column in columns {
        match column.described {
            // The server turns these into text itself, in the same way as for `sqlplus`.
            Travel::JSON | Travel::VECTOR => {
                column.travel = Travel::CLOB;
                column.form = 1;
                tell = true;
            }
            Travel::CLOB | Travel::BLOB | Travel::BFILE | Travel::LONG | Travel::LONG_RAW => {
                tell = true;
            }
            _ => {}
        }
    }
    tell
}

/// About how many bytes a row takes in memory.
pub fn weight(row: &[Value]) -> usize {
    let own = |value: &Value| match value {
        Value::Cell(cell) => cell.as_str().map_or(0, str::len),
        Value::Object(image) => image.len(),
        Value::Large(large) => large.locator.len() + large.start.len(),
        Value::Cursor { columns, .. } => size_of_val(&columns[..]),
        Value::Same | Value::Zoned(_) => 0,
    };
    row.iter()
        .map(|value| size_of::<Value>() + own(value))
        .sum()
}

/// Puts back what the server has left out because it is the same as in the row before.
pub fn repeat(row: Vec<Value>, before: Option<&Vec<Value>>) -> Vec<Value> {
    let value = |(index, value)| match value {
        Value::Same => before
            .and_then(|before| before.get(index))
            .cloned()
            .unwrap_or(Value::NULL),
        value => value,
    };
    row.into_iter().enumerate().map(value).collect()
}

/// From a text such as `+02:00 EUROPE/BERLIN`.
fn read_offset(text: &str) -> Option<(i32, String)> {
    let (offset, name) = text.split_once(' ')?;
    let (hours, minutes) = offset.split_once(':')?;
    let hours: i32 = hours.parse().ok()?;
    let minutes: i32 = minutes.parse().ok()?;
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    Some((hours * 60 + sign * minutes, name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_read_with_their_sign() {
        assert_eq!(
            read_offset("+02:00 EUROPE/BERLIN"),
            Some((120, "EUROPE/BERLIN".to_owned()))
        );
        assert_eq!(read_offset("-03:30 X").unwrap().0, -210);
        assert_eq!(read_offset("-00:30 X").unwrap().0, -30);
        assert_eq!(read_offset("x"), None);
    }
}
