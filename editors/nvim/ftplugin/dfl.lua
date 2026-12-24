if vim.b.did_ftplugin then return end
vim.b.did_ftplugin = true
vim.bo.commentstring = "; %s"
vim.bo.shiftwidth = 2
vim.bo.expandtab = true

local buf = vim.api.nvim_get_current_buf()
local function format()
  local tick = vim.api.nvim_buf_get_changedtick(buf)
  local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
  local eol = vim.bo[buf].fileformat == "dos" and "\r\n" or "\n"
  local input = table.concat(lines, eol) .. eol
  local result = vim.system({ "dfl", "fmt", "--stdin" }, { stdin = input }):wait(10000)
  if result.code ~= 0 or result.signal ~= 0 or (result.stdout == "" and input:find("%S")) then
    error("dfl fmt failed: " .. result.stderr, 0)
  end
  if tick ~= vim.api.nvim_buf_get_changedtick(buf) then
    error("DFL buffer changed while formatting", 0)
  end
  if table.concat(lines, "\n") .. "\n" ~= result.stdout then
    local view = vim.fn.winsaveview()
    local formatted = vim.split(result.stdout:gsub("\n$", ""), "\n", { plain = true })
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, formatted)
    vim.fn.winrestview(view)
  end
end

vim.api.nvim_buf_create_user_command(buf, "DflFormat", format, {})
local id = vim.api.nvim_create_autocmd("BufWritePre", {
  buffer = buf,
  callback = function()
    if vim.g.dfl_format_on_save == true then format() end
  end,
})
vim.b.undo_ftplugin = "setlocal commentstring< shiftwidth< expandtab< | delcommand -buffer DflFormat"
  .. " | lua vim.api.nvim_del_autocmd(" .. id .. ")"
