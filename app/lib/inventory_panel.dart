import 'dart:async';
import 'dart:io';
import 'package:file_selector/file_selector.dart';
import 'module_monitor.dart';
import 'secret_prompt.dart';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'common.dart';
import 'module_command.dart';

typedef InventoryReader =
    Future<List<ServiceRow>> Function(
      InventoryGrant,
      Future<bool> Function(String),
    );

class InventoryPanel extends StatefulWidget {
  const InventoryPanel({super.key, this.reader});
  final InventoryReader? reader;
  @override
  State<InventoryPanel> createState() => _InventoryPanelState();
}

class _InventoryPanelState extends State<InventoryPanel> {
  final distro = TextEditingController(text: 'Ubuntu');
  final search = TextEditingController();
  final server = TextEditingController();
  final namespace = TextEditingController(text: 'default');
  SecurityContext? ca;
  String? caName;
  bool picking = false;
  Inventory? service = Inventory.docker;
  List<ServiceRow>? rows;
  final selected = <String>{};
  bool issuesOnly = false;
  void Function()? pending;
  String? error;
  DateTime? at;
  void reset() {
    rows = null;
    selected.clear();
    issuesOnly = false;
    search.clear();
    error = null;
    at = null;
  }

  @override
  void dispose() {
    pending?.call();
    distro.dispose();
    server.dispose();
    namespace.dispose();
    search.dispose();
    super.dispose();
  }

  void stop() {
    pending?.call();
    setState(() {
      pending = null;
      error = 'Чтение отменено.';
    });
  }

  Future<void> chooseCA() async {
    setState(() {
      picking = true;
      reset();
      ca = null;
      caName = null;
    });
    try {
      final file = await openFile();
      if (file == null || !mounted) return;
      if (await file.length() > 16384) {
        throw const FormatException();
      }
      final bytes = <int>[];
      await for (final part in file.openRead()) {
        if (bytes.length + part.length > 16384) {
          throw const FormatException();
        }
        bytes.addAll(part);
      }
      final pem = ascii.decode(bytes);
      if (!pem.trim().startsWith('-----BEGIN CERTIFICATE-----') ||
          pem.contains('PRIVATE KEY')) {
        throw const FormatException();
      }
      ca = SecurityContext(withTrustedRoots: false)
        ..setTrustedCertificatesBytes(bytes);
      caName = file.name;
    } catch (_) {
      error = 'Выберите открытый PEM-сертификат до 16 КиБ.';
    } finally {
      if (mounted) {
        setState(() => picking = false);
      }
    }
  }

  Future<void> read() async {
    if (pending != null || picking) return;
    final source = service;
    late final Future<List<ServiceRow>> Function() run;
    late final void Function() cancel;
    if (source == null) {
      late final KubernetesGrant grant;
      try {
        grant = KubernetesGrant(server.text, namespace.text.trim());
      } on MonitorError catch (e) {
        setState(() {
          reset();
          error = e.message;
        });
        return;
      }
      cancel = grant.revoke;
      run = () => grant.read(
        trust: ca,
        approve: (uri) => confirm(
          context,
          'Прочитать Deployment один раз?',
          'GET $uri\n\nЗапрос таблицы Deployment. Сертификаты — ${caName ?? "системные"}. На следующем шаге потребуется токен с правом list в этом пространстве имён. В черновик попадут только выбранные строки.',
          'Прочитать',
        ),
        authorize: (uri) => showDialog<String>(
          context: context,
          builder: (_) => SecretPrompt(
            title: 'Передать токен один раз?',
            destination: 'Получатель\n${uri.origin}',
            label: 'Bearer-токен Kubernetes',
          ),
        ),
      );
    } else {
      final grant = InventoryGrant(source, distro.text.trim());
      cancel = grant.revoke;
      Future<bool> review(String cmd) => confirm(
        context,
        'Прочитать состояния один раз?',
        'Запуск WSL может запустить службы дистрибутива. Выбирайте доверенную систему. Rook покажет названия и состояния. Для передачи в чат выберите строки вручную.\n\n$cmd',
        'Прочитать',
      );
      run = () => widget.reader?.call(grant, review) ?? grant.read(review);
    }
    setState(() {
      reset();
      pending = cancel;
    });
    try {
      final result = await run();
      if (!mounted || pending != cancel) return;
      rows = result;
      at = DateTime.now().toUtc();
    } catch (e) {
      if (!mounted || pending != cancel) return;
      error = switch (e) {
        FormatException() => e.message,
        MonitorError() => e.message,
        TimeoutException() =>
          source == null
              ? 'Kubernetes не ответил за 10 секунд.'
              : 'WSL не ответила за 12 секунд.',
        StateError() => 'Чтение отменено.',
        _ =>
          source == null
              ? 'Проверьте адрес и доступ к Kubernetes.'
              : 'Проверьте установку WSL и права доступа.',
      };
    } finally {
      cancel();
      if (mounted && pending == cancel) {
        setState(() => pending = null);
      }
    }
  }

  void draft() {
    final picked = rows!.where((row) => selected.contains(row.name));
    final data = {
      'service': service?.title ?? 'Kubernetes Deployment',
      'utc': at!.toIso8601String(),
      'items': [
        for (final row in picked)
          {'name': row.name, 'state': row.state, 'detail': row.detail},
      ],
    };
    Navigator.pop(context, 'Данные о состоянии служб\n${jsonEncode(data)}');
  }

  @override
  Widget build(BuildContext context) {
    final busy = pending != null || picking;
    final all = rows ?? const <ServiceRow>[];
    final query = search.text.trim().toLowerCase();
    final visible = all
        .where(
          (row) =>
              (!issuesOnly || row.attention) &&
              '${row.name} ${row.state} ${row.detail}'.toLowerCase().contains(
                query,
              ),
        )
        .toList();
    final hidden =
        selected.length -
        visible.where((r) => selected.contains(r.name)).length;
    return Dialog(
      child: SizedBox(
        width: 680,
        height: 600,
        child: Padding(
          padding: const EdgeInsets.all(18),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      'Контейнеры и службы',
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                  const CloseButton(),
                ],
              ),
              SegmentedButton<Inventory?>(
                segments: [
                  for (final s in Inventory.values)
                    ButtonSegment<Inventory?>(value: s, label: Text(s.title)),
                  const ButtonSegment<Inventory?>(
                    value: null,
                    label: Text('Kubernetes'),
                  ),
                ],
                selected: {service},
                onSelectionChanged: busy
                    ? null
                    : (s) => setState(() {
                        reset();
                        service = s.single;
                        ca = null;
                        caName = null;
                      }),
              ),
              const SizedBox(height: 12),
              if (service == null)
                Row(
                  children: [
                    Expanded(
                      child: TextField(
                        controller: namespace,
                        enabled: !busy,
                        onChanged: (_) => setState(reset),
                        decoration: const InputDecoration(
                          labelText: 'Пространство имён',
                        ),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Flexible(
                      child: TextButton.icon(
                        onPressed: busy
                            ? null
                            : ca == null
                            ? chooseCA
                            : () => setState(() {
                                ca = null;
                                caName = null;
                                reset();
                              }),
                        icon: Icon(ca == null ? Icons.add : Icons.close),
                        label: Text(
                          caName ?? 'Свой CA · PEM',
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                    ),
                  ],
                ),
              Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: service == null ? server : distro,
                      enabled: !busy,
                      decoration: InputDecoration(
                        labelText: service == null
                            ? 'Адрес API · https://cluster:6443'
                            : 'Дистрибутив WSL',
                      ),
                      onChanged: (_) => setState(() {
                        reset();
                        if (ca != null) {
                          ca = null;
                          caName = null;
                          error =
                              'Адрес изменён. При необходимости выберите CA заново.';
                        }
                      }),
                    ),
                  ),
                  const SizedBox(width: 10),
                  if (picking)
                    const CircularProgressIndicator()
                  else if (busy)
                    FilledButton(onPressed: stop, child: const Text('Отозвать'))
                  else
                    FilledButton(
                      onPressed: read,
                      child: Text(rows == null ? 'Прочитать' : 'Обновить'),
                    ),
                ],
              ),
              if (error != null)
                Text(
                  error!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
              if (rows == null)
                Expanded(
                  child: Center(
                    child: Text(
                      busy
                          ? 'Ожидание ответа…'
                          : service == null
                          ? 'Готовность реплик Deployment. Нужен разовый Bearer-токен.'
                          : service == Inventory.docker
                          ? 'Локальные контейнеры, включая остановленные.'
                          : 'Системные службы, включая неактивные.',
                    ),
                  ),
                )
              else ...[
                TextField(
                  controller: search,
                  decoration: const InputDecoration(
                    hintText: 'Поиск по имени и состоянию',
                    prefixIcon: Icon(Icons.search),
                  ),
                  onChanged: (_) => setState(() {}),
                ),
                Wrap(
                  spacing: 12,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    FilterChip(
                      label: Text(
                        'Требуют внимания · ${all.where((r) => r.attention).length}',
                      ),
                      selected: issuesOnly,
                      onSelected: (v) => setState(() => issuesOnly = v),
                    ),
                    Text('Показано ${visible.length} из ${all.length}'),
                  ],
                ),
                Expanded(
                  child: visible.isEmpty
                      ? const Center(child: Text('Список пуст'))
                      : ListView.builder(
                          itemCount: visible.length,
                          itemBuilder: (context, i) {
                            final row = visible[i];
                            final picked = selected.contains(row.name);
                            return CheckboxListTile(
                              key: ValueKey(row.name),
                              value: picked,
                              title: Text(
                                row.name,
                                maxLines: 2,
                                overflow: TextOverflow.ellipsis,
                              ),
                              subtitle: Text(
                                [
                                  row.state,
                                  row.detail,
                                ].where((s) => s.isNotEmpty).join(' · '),
                              ),
                              secondary: row.attention
                                  ? Icon(
                                      Icons.warning_amber,
                                      color: Theme.of(
                                        context,
                                      ).colorScheme.error,
                                    )
                                  : null,
                              onChanged: !picked && selected.length >= 20
                                  ? null
                                  : (v) => setState(() {
                                      if (v == true) {
                                        selected.add(row.name);
                                      } else {
                                        selected.remove(row.name);
                                      }
                                    }),
                            );
                          },
                        ),
                ),
                Wrap(
                  alignment: WrapAlignment.end,
                  spacing: 10,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      'Выбрано ${selected.length}/20${hidden > 0 ? " · скрыто $hidden" : ""}',
                    ),
                    TextButton(
                      onPressed: selected.isEmpty
                          ? null
                          : () => setState(selected.clear),
                      child: const Text('Снять выбор'),
                    ),
                    FilledButton(
                      onPressed: selected.isEmpty || hidden > 0 ? null : draft,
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
