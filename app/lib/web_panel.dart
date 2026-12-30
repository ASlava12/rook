import 'dart:async';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';
import 'common.dart';
import 'web_page.dart';

class WebPanel extends StatefulWidget {
  const WebPanel({super.key, this.load});
  final Future<WebPage> Function(PageGrant, Future<bool> Function(Uri))? load;
  @override
  State<WebPanel> createState() => _WebPanelState();
}

class _WebPanelState extends State<WebPanel> {
  final address = TextEditingController(), search = TextEditingController();
  final history = <WebPage>[];
  final picked = <int>{};
  int index = -1;
  String? error;
  PageGrant? pending;
  WebPage? get page => index < 0 ? null : history[index];
  @override
  void dispose() {
    pending?.revoke();
    address.dispose();
    search.dispose();
    super.dispose();
  }

  void restore(int i) {
    index = i;
    address.text = page!.uri.toString();
    search.clear();
    picked.clear();
    error = null;
  }

  void cancel() {
    pending?.revoke();
    setState(() {
      pending = null;
      error = 'Чтение остановлено.';
    });
  }

  Future<void> open(String raw, {bool external = false}) async {
    if (pending != null) return;
    late final Uri uri;
    try {
      uri = pageAddress(raw.trim());
    } on FormatException catch (e) {
      setState(() => error = e.message);
      return;
    }
    if (external) {
      if (await confirm(
            context,
            'Открыть в системном браузере?',
            'Адрес будет передан браузеру с его настройками, учётными записями и историей.\n\n$uri',
            'Открыть',
          ) &&
          mounted) {
        try {
          if (await launchUrl(uri, mode: LaunchMode.externalApplication)) {
            return;
          }
        } catch (_) {}
        if (mounted) setState(() => error = 'Не удалось открыть браузер.');
      }
      return;
    }
    final job = PageGrant(uri);
    setState(() {
      pending = job;
      error = null;
    });
    try {
      Future<bool> review(Uri url) => confirm(
        context,
        'Прочитать страницу?',
        'Один запрос GET без cookies и автоматических переходов. Проверьте адрес и параметры перед отправкой.\n\n$url',
        'Загрузить',
      );
      final response =
          await (widget.load?.call(job, review) ?? job.read(review));
      if (!mounted || pending != job) return;
      history.removeRange(index + 1, history.length);
      history.add(response);
      if (history.length > 8) history.removeAt(0);
      restore(history.length - 1);
    } catch (e) {
      if (!mounted || pending != job) return;
      error = switch (e) {
        StateError() => 'Запрос отменён.',
        TimeoutException() => 'Время чтения истекло.',
        HandshakeException() => 'Не удалось проверить TLS.',
        FormatException() => e.message,
        _ => 'Не удалось прочитать страницу. Проверьте адрес и подключение.',
      };
    } finally {
      job.revoke();
      if (mounted && pending == job) setState(() => pending = null);
    }
  }

  Future<void> share(WebPage current) async {
    try {
      final text = current.draft(picked);
      if (await confirm(
            context,
            'Добавить в черновик?',
            'Проверьте фрагменты на наличие секретов.\n\n$text',
            'Добавить',
          ) &&
          mounted &&
          current == page) {
        Navigator.pop(context, text);
      }
    } on FormatException catch (e) {
      setState(() => error = e.message);
    }
  }

  @override
  Widget build(BuildContext context) {
    final busy = pending != null;
    final current = page;
    final query = search.text.toLowerCase().trim();
    final shown = [
      if (current != null)
        for (final entry in current.blocks.indexed)
          if (query.isEmpty || entry.$2.text.toLowerCase().contains(query))
            entry.$1,
    ];
    final hidden = picked.length - shown.where(picked.contains).length;
    return Dialog(
      child: SizedBox(
        width: 900,
        height: 700,
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  IconButton(
                    tooltip: 'Назад',
                    onPressed: busy || index < 1
                        ? null
                        : () => setState(() => restore(index - 1)),
                    icon: const Icon(Icons.arrow_back),
                  ),
                  IconButton(
                    tooltip: 'Вперёд',
                    onPressed: busy || index + 1 >= history.length
                        ? null
                        : () => setState(() => restore(index + 1)),
                    icon: const Icon(Icons.arrow_forward),
                  ),
                  Expanded(
                    child: TextField(
                      autofocus: true,
                      controller: address,
                      enabled: !busy,
                      autocorrect: false,
                      enableSuggestions: false,
                      onSubmitted: open,
                      decoration: const InputDecoration(
                        hintText: 'https://…',
                        labelText: 'Адрес страницы',
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: busy ? 'Остановить' : 'Прочитать',
                    onPressed: busy ? cancel : () => open(address.text),
                    icon: Icon(
                      busy ? Icons.stop : Icons.arrow_circle_right_outlined,
                    ),
                  ),
                  IconButton(
                    tooltip: 'Открыть в системном браузере',
                    onPressed: busy
                        ? null
                        : () => open(address.text, external: true),
                    icon: const Icon(Icons.open_in_new),
                  ),
                  const CloseButton(),
                ],
              ),
              if (busy) const LinearProgressIndicator(),
              if (error != null)
                Text(
                  error!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
              if (current == null)
                const Expanded(
                  child: Center(
                    child: Text(
                      'Чтение HTML и текста до 1 МиБ без скриптов и изображений.\nДля интерактивных страниц откройте ссылку в системном браузере.',
                      textAlign: TextAlign.center,
                    ),
                  ),
                )
              else ...[
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 8),
                  child: Text(
                    'Источник · ${current.uri}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(color: dim),
                  ),
                ),
                if (current.truncated)
                  const Text('Отображена только часть страницы.'),
                TextField(
                  controller: search,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(
                    prefixIcon: Icon(Icons.search),
                    hintText: 'Поиск на странице',
                  ),
                ),
                Expanded(
                  child: shown.isEmpty
                      ? const Center(child: Text('Нет текста для отображения'))
                      : ListView.builder(
                          key: ValueKey((current, query)),
                          itemCount: shown.length,
                          itemBuilder: (context, j) {
                            final i = shown[j],
                                block = current.blocks[i],
                                link = block.link;
                            return Row(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                if (block.kind != 'redirect')
                                  Checkbox(
                                    value: picked.contains(i),
                                    onChanged:
                                        busy ||
                                            picked.length >= 20 &&
                                                !picked.contains(i)
                                        ? null
                                        : (v) => setState(() {
                                            error = null;
                                            if (v == true) {
                                              picked.add(i);
                                            } else {
                                              picked.remove(i);
                                            }
                                          }),
                                  ),
                                Expanded(
                                  child: Padding(
                                    padding: const EdgeInsets.symmetric(
                                      vertical: 9,
                                    ),
                                    child: SelectableText(
                                      block.text,
                                      style: switch (block.kind) {
                                        'heading' => Theme.of(
                                          context,
                                        ).textTheme.titleLarge,
                                        'pre' => const TextStyle(
                                          fontFamily: 'monospace',
                                        ),
                                        _ => const TextStyle(height: 1.45),
                                      },
                                    ),
                                  ),
                                ),
                                if (link != null)
                                  IconButton(
                                    tooltip: 'Перейти · $link',
                                    icon: const Icon(Icons.link),
                                    onPressed: busy
                                        ? null
                                        : () => open(link.toString()),
                                  ),
                              ],
                            );
                          },
                        ),
                ),
                Wrap(
                  alignment: WrapAlignment.end,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  spacing: 10,
                  children: [
                    Text(
                      'Выбрано ${picked.length}/20${hidden > 0 ? " · скрыто $hidden" : ""}',
                    ),
                    TextButton(
                      onPressed: picked.isEmpty
                          ? null
                          : () => setState(picked.clear),
                      child: const Text('Снять выбор'),
                    ),
                    FilledButton(
                      onPressed: busy || picked.isEmpty || hidden > 0
                          ? null
                          : () => share(current),
                      child: const Text('В черновик'),
                    ),
                  ],
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}
