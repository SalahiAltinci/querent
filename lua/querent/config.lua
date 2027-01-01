--- What the user can change. Everything works without it.
local M = {}

--- A key is a text, a list of texts, or false for none.
M.options = {
  --- The `querent` program. Without it: `bin/querent` in the plugin's folder, the one on the
  --- PATH, then the one that `cargo build --release` has built in the plugin's folder.
  program = nil,
  --- How many rows of a statement the engine keeps.
  max_rows = 5000,
  --- Show the most important keys in Querent's windows.
  hints = true,
  --- Offer completion while typing. It is off by itself next to a completion plugin.
  completion = true,
  --- Ask before an `update` or `delete` without a `where` changes every row. On a production
  --- database every change asks, whatever this says.
  ask_without_where = true,
  --- Ask for the values of parameters such as `:id`, `?` and `$1` before a statement runs.
  ask_parameters = true,
  --- `:quit` in a file closes its tab when there are others, instead of leaving Neovim.
  quit_closes_tab = true,
  --- The case of keywords after formatting: `keep`, `upper` or `lower`.
  keyword_case = 'keep',
  --- Write down what runs in a file, for `:Querent history`.
  history = true,
  keys = {
    --- In SQL buffers with a connection. A mapping of the user always wins there.
    sql = {
      run = '<CR>',
      run_file = 'g<CR>',
      run_always = { '<C-CR>', '<D-CR>' },
      run_typing = '<C-j>',
      --- Format the statement at the cursor, or the selected ones. Also in a file without a
      --- connection.
      format = 'g=',
      --- The same, also while typing: Cmd-Alt-L, where the terminal sends it.
      format_always = '<D-M-l>',
      cancel = '<C-c>',
      connection = 'gs',
      next = 'L',
      previous = 'H',
      tabs = 'gb',
      close = 'gX',
      history = 'gh',
      table = 'gd',
      history_always = '<D-e>',
      table_always = '<D-b>',
      help = 'g?',
    },
    results = {
      open = { '<CR>', '<2-LeftRelease>' },
      record = 'K',
      follow = 'gd',
      back = { '<BS>', '<C-o>' },
      copy = 'Y',
      copy_cell = 'yc',
      copy_row = 'yy',
      copy_selection = 'y',
      next_cell = '<Tab>',
      previous_cell = '<S-Tab>',
      sort = 'S',
      filter = 'f',
      all_rows = 'F',
      edit = { 'i', 'e' },
      append = 'a',
      append_end = 'A',
      replace = { 's', 'C' },
      replace_rows = { 's', 'c' },
      paste = { 'p', 'P' },
      null = 'gn',
      new_row = 'o',
      copy_to_new = 'yp',
      delete_row = 'dd',
      delete_rows = 'd',
      undo = 'u',
      redo = '<C-r>',
      revert = 'U',
      again = '.',
      save = '<C-s>',
      select_down = '<S-Down>',
      select_up = '<S-Up>',
      next = 'L',
      previous = 'H',
      tabs = 'gb',
      keep = 'gp',
      close = 'gX',
      more = 'M',
      messages = 'm',
      history = { 'gh', '<D-e>' },
      cancel = '<C-c>',
      hide = 'q',
      help = 'g?',
    },
    --- In the window with one row. All others are those of the results.
    record = {
      next_row = 'J',
      previous_row = 'K',
      search = '/',
      leave = { 'q', '<Esc>' },
    },
    sidebar = {
      open = '<CR>',
      expand = { '<Right>', 'l' },
      collapse = { '<Left>', 'h' },
      console = 'c',
      new_console = 'C',
      history = { 'gh', '<D-e>' },
      use = 'u',
      rows = 'r',
      definition = 'd',
      search = '/',
      refresh = 'R',
      add = 'a',
      edit = 'e',
      rename = 'n',
      test = 't',
      remove = 'D',
      hide = 'q',
      help = 'g?',
    },
  },
}

--- Refuses names that don't exist. A typo would otherwise change nothing and say nothing.
local function check(given, known, path)
  for name, value in pairs(given) do
    local here = path .. name
    if known[name] == nil and here ~= 'program' then
      error(('querent: there is no option `%s`. `:help querent-options` lists them'):format(here), 0)
    end
    if type(known[name]) == 'table' and not vim.islist(known[name]) then
      if type(value) ~= 'table' then
        error(('querent: the option `%s` has to be a table'):format(here), 0)
      end
      check(value, known[name], here .. '.')
    end
  end
end

function M.set(given)
  check(given, M.options, '')
  M.options = vim.tbl_deep_extend('force', M.options, given)
end

return M
