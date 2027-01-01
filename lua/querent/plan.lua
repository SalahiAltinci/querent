--- Shows how a database runs a statement: the plan of it, and where the time went when it was measured.
---
--- The engine writes the statement that asks for the plan, and `run.lua` runs it like any other. What
--- the database answers stays as it is. Only the part of the time that each step took by itself is
--- written in front of it, because a plan says how long a step took together with those below.
local async = require('querent.async')
local client = require('querent.client')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.plan')

--- A step that took at least this much of the time stands out.
local MUCH = 0.3

--- What can be measured while it runs, by the kind of the database.
local MEASURES = { postgres = true, mysql = true }

--- What has plans.
local PLANS = { postgres = true, mysql = true, sqlite = true, oracle = true }

--- Whether this measures in the way of MySQL, which finds the rows that a statement would change and
--- changes none. MariaDB writes `analyze` alone, and runs all of it.
local function only_reads(order, text)
  return order.rules.kind == 'mysql' and vim.startswith(text, 'explain analyze ')
end

--- The statement to run for the plan of another one, or nothing and the reason. `how` is `shown` or
--- `measured`. Has to be called with `async.go`.
---
--- - `plan`: `how`
--- - `explains`: the other statement
--- - `is_doubtful`: nobody is certain that it changes nothing, which the user of a production database
---   has to agree to. For a plan that is only shown, `class` is `read` all the same
--- - `ahead`: how many characters are in front of the other one
function M.statement(order, statement, how)
  local answer, err = client.request('querent/explain', {
    connection = order.connection,
    sql = statement.text,
    how = how,
  })
  if not answer then
    return nil, client.describe(err)
  end
  local is_shown = how == 'shown'
  return {
    text = answer.text,
    range = statement.range,
    class = answer.class,
    is_doubtful = answer.doubtful,
    everyRow = not is_shown and not only_reads(order, answer.text) and statement.everyRow or nil,
    mayCommit = not is_shown and statement.mayCommit or nil,
    secret = statement.secret,
    with = statement.with,
    plan = how,
    explains = statement,
    ahead = vim.fn.strchars(answer.text) - vim.fn.strchars(statement.text),
  }
end

--- What the user has to know before the statement of a plan runs: a title and a sentence.
function M.warning(order, statement)
  if statement.plan == 'shown' then
    return 'PRODUCTION: ' .. order.connection,
      order.rules.kind == 'oracle' and 'While Oracle plans a statement, a SQL macro in it can write:'
        or 'Querent isn\'t certain that planning this changes nothing:'
  end
  local title = (order.rules.production and 'PRODUCTION: ' or 'Measure on ') .. order.connection
  if only_reads(order, statement.text) then
    return title, 'To measure it, MySQL reads what this statement reads. It changes no row, but the functions in it run:'
  end
  return title,
    order.session.transaction == 'open'
        and 'To measure it, the database runs this statement. It changes what the open transaction keeps or undoes:'
      or 'To measure it, the database runs this statement, and what it changes stays:'
end

-- Where the time went

--- The steps of a plan, by line: their name, how deep they are, and how long one took in milliseconds,
--- with those below it and by itself. Also how many `rows` came out of each, in how many `loops`, and in
--- PostgreSQL the `filter` and how many rows it has `removed`. Nothing for a plan without times.
---
--- PostgreSQL and MySQL write them alike: a step begins with `->`, further to the right than the one
--- that it belongs to, and has `(actual time=0.01..0.25 rows=3 loops=2)`, for each loop.
function M.steps(lines)
  local steps, stack, extras, are_timed = {}, {}, {}, false
  local cte
  for number, line in ipairs(lines) do
    local arrow = line:find('->', 1, true)
    local is_step = arrow and line:sub(1, arrow - 1):find('^%s*$') ~= nil
    if is_step or number == 1 then
      local at = is_step and arrow or 0
      while #stack > 0 and stack[#stack].at >= at do
        table.remove(stack)
      end
      local above = stack[#stack]
      local time, loops = line:match('actual time=%S-%.%.(%S+) .-loops=([^%s%)]+)')
      time, loops = tonumber(time), tonumber(loops)
      local rows = line:match('actual time=%S+ rows=([^%s%)]+)')
      are_timed = are_timed or time ~= nil
      local split = above and above.splits or 1
      local its = {
        line = number,
        at = at,
        above = above,
        name = vim.trim((line:sub(is_step and arrow + 2 or 1):gsub('%s+%(cost=.*', ''):gsub('%s+%(actual .*', ''))),
        -- Under `Gather`, several processes work at the same time, and their loops are added up.
        total = time and time * (loops or 1) / split or 0,
        splits = split,
        cte = cte,
        rows = tonumber(rows),
        loops = loops,
      }
      cte = nil
      table.insert(stack, its)
      table.insert(steps, its)
    else
      local workers = tonumber(line:match('^%s*Workers Launched: (%d+)'))
      if workers and #stack > 0 then
        stack[#stack].splits = stack[#stack].splits * (workers + 1)
      end
      local its = stack[#stack]
      if its then
        its.filter = line:match('^%s*Filter: (.+)$') or its.filter
        its.removed = tonumber(line:match('^%s*Rows Removed by Filter: (%d+)')) or its.removed
      end
      cte = line:match('^%s*CTE (.+)$')
      -- A foreign key that has to be checked can take most of the time.
      local trigger, time = line:match('^(Trigger .-): time=(%S+)')
      if trigger and tonumber(time) then
        table.insert(extras, { line = number, name = trigger, own = tonumber(time), total = tonumber(time) })
      end
    end
  end
  if not are_timed then
    return {}
  end
  for _, its in ipairs(steps) do
    its.own = its.own or its.total
    if its.cte then
      -- It runs when somebody reads from it, which is where its time counts.
      local rest = its.total
      for _, reader in ipairs(steps) do
        if rest > 0 and vim.startswith(reader.name .. ' ', ('CTE Scan on %s '):format(its.cte)) then
          local part = math.min(rest, reader.total)
          reader.own, rest = (reader.own or reader.total) - part, rest - part
        end
      end
    elseif its.above then
      its.above.own = (its.above.own or its.above.total) - its.total
    end
  end
  return vim.list_extend(steps, extras)
end

--- The column of a table that one side of a comparison is, or nothing when it is something else. `alias`:
--- how the plan calls the table.
local function column_in(side, alias)
  local name = vim.trim((side:gsub('::.*$', ''):gsub('^%(+', ''):gsub('%)+$', '')))
  local table_name, column = name:match('^([%w_$"`]+)%.([%w_$"`]+)$')
  column = column or name:match('^[%a_"`][%w_$"`]*$')
  if not column or table_name and table_name ~= alias or vim.list_contains({ 'true', 'false', 'null' }, column:lower()) then
    return nil
  end
  return (column:gsub('["`]', ''))
end

--- Whether one side of a comparison is the same for all rows of a table: a value, a list of them, or a
--- column of another table.
local function is_fixed(side, alias)
  local text = side:gsub('::[%w_ ]+', ''):gsub('([%w_$"`]+)%.[%w_$"`]+', function(table_name)
    return table_name ~= alias and '' or nil
  end)
  for _, known in ipairs({ 'ANY', 'now%(%)', 'CURRENT_%u+', 'TIMESTAMP', 'DATE' }) do
    text = text:gsub(known, '')
  end
  return not text:find('%a')
end

--- The columns that a condition compares, if an index on one of them could find the rows: not with `or`,
--- and nothing for a comparison such as `<>` or `like`, or for what a function makes of a column.
local function columns_of(condition, alias)
  local text = condition:gsub("'[^']*'", "''")
  if (' ' .. text:lower() .. ' '):find('%Wor%W') then
    return {}
  end
  local found = {}
  for _, part in ipairs(vim.split(text:gsub('%s[Aa][Nn][Dd]%s', '\0'), '\0', { plain = true })) do
    local left, comparison, right = part:match('^(.-)%s+([<>=]+)%s+(.+)$')
    if not left then
      left, comparison = part:match('^(.-)%s+(between)%s*'), '='
    end
    local column
    if left and comparison ~= '<>' then
      column = is_fixed(right or '', alias) and column_in(left, alias) or right and is_fixed(left, alias) and column_in(right, alias)
    end
    if column and not vim.list_contains(found, column) then
      table.insert(found, column)
    end
  end
  return found
end

--- From so many rows on it matters how they are found, and if at most this part of them was kept.
local MANY, FEW = 1000, 0.1

--- One plain sentence about the slowest step, when it has read a table row by row and kept few of them.
--- These are the numbers of the plan. That an index would be faster is likely and not certain, and the plan
--- doesn't say whether there is one that it can't use. Nothing when the numbers don't show it.
function M.advice(lines)
  local steps, sum = M.steps(lines), 0
  for _, its in ipairs(steps) do
    sum = sum + math.max(0, its.own)
  end
  local slowest
  for _, its in ipairs(steps) do
    local own, read, kept, condition = math.max(0, its.own), nil, nil, nil
    local name = its.name:match('Seq Scan on (.+)$')
    if name and its.rows and its.removed then
      kept, condition = its.rows * its.loops, its.filter
      read = kept + its.removed * its.loops
    elseif its.above and its.above.rows and its.rows and its.above.name:find('^Filter: ') then
      -- MySQL writes the condition as a step of its own.
      name = its.name:match('^Table scan on (.+)$')
      kept, condition = its.above.rows * its.above.loops, its.above.name:match('^Filter: (.+)$')
      read, own = its.rows * its.loops, own + math.max(0, its.above.own)
    end
    if name and read and read >= MANY and kept <= read * FEW and sum > 0 and own / sum >= MUCH and own > (slowest and slowest.own or 0) then
      slowest = { own = own, read = read, kept = kept, name = name, condition = condition or '', is_rounded = its.loops > 1 }
    end
  end
  if not slowest then
    return nil
  end
  -- `orders o`: the second name is how the rest of the plan calls it.
  local relation, alias = slowest.name:match('^(%S+)%s*(%S*)$')
  relation = relation or slowest.name
  alias = alias ~= '' and alias or relation:match('[^.]+$')
  local columns = columns_of(slowest.condition, alias)
  -- For more than one loop, the database gives only the average.
  local about = slowest.is_rounded and 'about ' or ''
  return ('The database has read %s%s of %s, one after the other, and kept %s%s.%s'):format(
    about,
    util.many(math.floor(slowest.read + 0.5), 'row'),
    relation,
    about,
    util.count(math.floor(slowest.kept + 0.5)),
    #columns > 0
        and #columns <= 3
        and (' An index on %s may help. If there is one, this plan doesn\'t use it.'):format(table.concat(columns, ' or '))
      or ''
  )
end

--- What part of all the time each step took by itself, by line, and the line with the most.
function M.shares(lines)
  local steps = M.steps(lines)
  local sum = 0
  for _, its in ipairs(steps) do
    -- The times are rounded, and a part that runs once can count twice.
    its.own = math.max(0, its.own)
    sum = sum + its.own
  end
  local shares, most = {}, nil
  for _, its in ipairs(steps) do
    local share = sum > 0 and its.own / sum or 0
    shares[its.line] = share
    if not most or share > most.share then
      most = { share = share, name = its.name, line = its.line }
    end
  end
  return shares, most
end

local function percent(share)
  return share >= 0.01 and ('%d%%'):format(math.floor(share * 100 + 0.5)) or '<1%'
end

-- On the screen

--- The lines for an answer with a plan as text: what there is to know about it, and the plan itself.
--- Keeps in `tab.tree` which lines the plan has, from 1, the shares by line of the plan, and its text.
function M.lines(tab, its)
  local text = vim.split(its.text, '\n', { plain = true })
  while #text > 1 and text[#text]:find('^%s*$') do
    table.remove(text)
  end
  local lines, shares, most = {}, nil, nil
  if tab.truncated then
    table.insert(lines, ' This plan is too long to be all here. A part of it is missing.')
  end
  if tab.plan == 'shown' and MEASURES[tab.database] then
    table.insert(lines, ' Estimates. `:Querent explain analyze` runs the statement and measures.')
  elseif tab.plan == 'measured' then
    if tab.class ~= 'read' and its.note then
      -- What the statement has changed matters more than how long that took.
      table.insert(lines, ' ' .. its.note)
    end
    -- Of a part of the plan, they would be wrong.
    shares, most = M.shares(tab.truncated and {} or text)
    if vim.tbl_count(shares) > 1 then
      table.insert(
        lines,
        (' In front: each step\'s own part of the time. Most: %s, %s'):format(most.name, percent(most.share))
      )
    else
      shares = nil
    end
    local advice = not tab.truncated and M.advice(text)
    if advice then
      table.insert(lines, ' ' .. advice)
    end
  end
  if #lines > 0 then
    table.insert(lines, '')
  end
  tab.tree = { first = #lines + 1, last = #lines + #text, shares = shares, text = table.concat(text, '\n') }
  return vim.list_extend(lines, text)
end

--- Colors what `M.lines` has returned, which begins behind line `before` of the buffer, and writes the
--- shares in front.
function M.paint(tab, before)
  local function mark(number, from, options)
    vim.api.nvim_buf_set_extmark(tab.buffer, marks, before + number - 1, from, options)
  end
  local tree = tab.tree
  local lines = vim.api.nvim_buf_get_lines(tab.buffer, before, before + tree.last, false)
  for number, line in ipairs(lines) do
    if number < tree.first then
      mark(number, 0, { end_col = #line, hl_group = 'QuerentInfo' })
    else
      local front = { { ' ' } }
      if tree.shares then
        local share = tree.shares[number - tree.first + 1]
        local group = share and (share >= MUCH and 'QuerentWarning' or share >= 0.05 and 'QuerentInfo') or 'QuerentDim'
        front = { { ('%5s  '):format(share and percent(share) or ''), group } }
      end
      mark(number, 0, { virt_text = front, virt_text_pos = 'inline' })
      local from, to = line:find('%(cost=[^)]*%)')
      if from then
        mark(number, from - 1, { end_col = to, hl_group = 'QuerentDim' })
      end
    end
  end
end

-- Asking for one

--- Shows the plan of the statement under the cursor, of the one in some `lines`, or of the one whose
--- result this is. `how` is `shown` or `measured`.
function M.explain(how, lines)
  local buffer = vim.api.nvim_get_current_buf()
  local results = require('querent.results')
  local tab = results.tab_of(buffer) or require('querent.record').tab_in(buffer)
  if not tab and lines then
    require('querent.buffers').run_lines(buffer, lines[1], lines[2], how)
    return
  elseif not tab then
    require('querent.buffers').run_statement(buffer, how)
    return
  end
  local follow = require('querent.follow')
  if follow.is_gone(tab) or follow.is_elsewhere(tab) then
    return
  end
  require('querent.record').close()
  async.go(require('querent.run').run, tab.session, { text = tab.planned or tab.sql }, {
    plan = how,
    version = tab.version,
    from = follow.from(tab),
    is_noted = true,
  })
end

-- The menu of the right mouse button

local ENTRIES = {
  { name = 'Explain plan', command = 'explain', kinds = PLANS },
  { name = 'Explain analyze plan', command = 'explain analyze', kinds = MEASURES },
}

--- Puts the entries on top of the menu, in a file with a connection, and takes them away elsewhere.
--- It is a menu of Neovim for all windows.
local function arrange_menu()
  local name = vim.b.querent
  local rules = name and require('querent.connections').rules(name)
  local has_any = false
  for index, its in ipairs(ENTRIES) do
    local path = 'PopUp.' .. its.name:gsub(' ', '\\ ')
    vim.cmd('silent! aunmenu ' .. path)
    -- While nobody knows the kind yet, whoever clicks learns whether it has that.
    if name and (not rules or its.kinds[rules.kind]) then
      has_any = true
      vim.cmd(('anoremenu <silent> .%d %s <Cmd>Querent %s<CR>'):format(10 + index, path, its.command))
    end
  end
  vim.cmd('silent! aunmenu PopUp.-querent-')
  if has_any then
    vim.cmd('anoremenu .19 PopUp.-querent- <Nop>')
  end
end

vim.api.nvim_create_autocmd('MenuPopup', {
  group = vim.api.nvim_create_augroup('querent.plan', {}),
  desc = 'The plan of a statement in the menu of the right mouse button',
  callback = arrange_menu,
})

return M
