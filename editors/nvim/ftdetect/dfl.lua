-- Файлы .dfl определяются как filetype dfl.
vim.filetype.add({
  extension = { dfl = "dfl" },
})

-- Пока своей грамматики нет: используем Tree-sitter парсер Scheme,
-- зарегистрированный под именем dfl. Запросы подсветки берутся из
-- queries/dfl/highlights.scm.
vim.treesitter.language.register("scheme", "dfl")
