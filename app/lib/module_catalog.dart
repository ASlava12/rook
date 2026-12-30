import 'dart:io';
import 'package:flutter/material.dart';

enum DesktopModule {
  wasm(
    Icons.memory,
    'Локальные модули WASM',
    'Текст, строки журнала, сводка коммитов Git',
    'webassembly фильтр логов заголовки markdown',
  ),
  mcp(
    Icons.extension_outlined,
    'Инструменты MCP',
    'Серверы текущего чата',
    'формы плагины',
  ),
  terminal(
    Icons.terminal,
    'Терминал Rterm',
    'PowerShell и подключение по SSH',
    'консоль shell',
  ),
  mail(
    Icons.mail_outline,
    'Почта',
    'Чтение EML и черновик в почтовом клиенте',
    'email mail письмо',
  ),
  telegram(
    Icons.send_outlined,
    'Telegram',
    'Чаты бота, входящие и очередь доставки',
    'бот сообщения bot',
  ),
  browser(
    Icons.language,
    'Браузер',
    'Чтение страниц и выбор фрагментов',
    'web html интернет ссылки документация',
  ),
  files(
    Icons.folder_open,
    'Файлы проекта',
    'PDF, Markdown, текст и изменения Git',
    'diff дерево папки',
  ),
  office(
    Icons.description_outlined,
    'Word и Excel',
    'Выбрать абзацы DOCX или ячейки XLSX',
    'документы таблицы',
  ),
  graph(
    Icons.hub_outlined,
    'Граф и память',
    'Связи файлов, знания и пространства памяти',
    'поиск графы заметки контекст',
  ),
  automations(
    Icons.schedule_outlined,
    'Автоматизации',
    'Расписания, события и история запусков',
    'планировщик таймер задачи webhook расписание',
  ),
  journal(
    Icons.fact_check_outlined,
    'Журнал задачи',
    'Цель и ход выполнения в этом чате',
    'задачи прогресс',
  ),
  schema(
    Icons.storage_outlined,
    'Схема базы данных',
    'SQLite, PostgreSQL и MySQL',
    'бд postgres sql',
  ),
  inventory(
    Icons.dns_outlined,
    'Docker, Kubernetes и systemd',
    'Deployment в кластере и службы WSL',
    'контейнеры k8s',
  ),
  monitor(
    Icons.monitor_heart_outlined,
    'Prometheus, Grafana и Zabbix',
    'Сбор метрик, база Grafana и открытые проблемы',
    'мониторинг',
  ),
  dictate(
    Icons.mic_none,
    'Диктовка',
    'Микрофон и локальное распознавание Whisper Base',
    'голос аудио речь',
  ),
  speech(
    Icons.volume_up_outlined,
    'Синтез речи',
    'Системные голоса Windows',
    'tts озвучить текст',
  );

  const DesktopModule(this.icon, this.title, this.subtitle, this.keywords);
  final IconData icon;
  final String title, subtitle, keywords;
  bool matches(String query) {
    final text = '$title $subtitle $keywords'.toLowerCase();
    return query
        .toLowerCase()
        .trim()
        .split(RegExp(r'\s+'))
        .every(text.contains);
  }
}

class ModuleCatalog extends StatefulWidget {
  const ModuleCatalog({
    super.key,
    required this.hasSession,
    required this.chatReady,
  });
  final bool hasSession, chatReady;
  @override
  State<ModuleCatalog> createState() => _ModuleCatalogState();
}

class _ModuleCatalogState extends State<ModuleCatalog> {
  final search = TextEditingController();
  @override
  void dispose() {
    search.dispose();
    super.dispose();
  }

  String? reason(DesktopModule m) {
    if ((m == DesktopModule.mcp || m == DesktopModule.journal) &&
        !widget.hasSession) {
      return 'Откройте существующий чат';
    }
    if (!widget.chatReady &&
        const {
          DesktopModule.terminal,
          DesktopModule.dictate,
          DesktopModule.journal,
        }.contains(m)) {
      return 'Дождитесь загрузки чата';
    }
    return null;
  }

  List<DesktopModule> results(String query) => DesktopModule.values
      .where(
        (m) =>
            (Platform.isWindows || m != DesktopModule.speech) &&
            m.matches(query),
      )
      .toList();
  @override
  Widget build(BuildContext context) {
    final entries = results(search.text);
    return Dialog(
      child: SizedBox(
        width: 560,
        height: 600,
        child: Column(
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(20, 10, 10, 8),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      'Модули',
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                  const CloseButton(),
                ],
              ),
            ),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16),
              child: TextField(
                controller: search,
                autofocus: true,
                decoration: InputDecoration(
                  prefixIcon: const Icon(Icons.search),
                  hintText: 'Поиск по названию или задаче',
                  suffixIcon: search.text.isEmpty
                      ? null
                      : IconButton(
                          tooltip: 'Очистить поиск',
                          icon: const Icon(Icons.clear),
                          onPressed: () => setState(search.clear),
                        ),
                ),
                onChanged: (_) => setState(() {}),
                onSubmitted: (query) {
                  final entries = results(query);
                  if (entries.length == 1 && reason(entries.single) == null) {
                    Navigator.pop(context, entries.single);
                  }
                },
              ),
            ),
            const SizedBox(height: 8),
            Expanded(
              child: entries.isEmpty
                  ? const Center(child: Text('Модули не найдены'))
                  : ListView.builder(
                      key: ValueKey(search.text),
                      itemCount: entries.length,
                      itemBuilder: (context, index) {
                        final item = entries[index], blocked = reason(item);
                        return ListTile(
                          leading: Icon(item.icon),
                          title: Text(item.title),
                          subtitle: Text(blocked ?? item.subtitle),
                          enabled: blocked == null,
                          onTap: blocked != null
                              ? null
                              : () => Navigator.pop(context, item),
                        );
                      },
                    ),
            ),
          ],
        ),
      ),
    );
  }
}
