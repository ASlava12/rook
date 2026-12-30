import 'dart:async';
import 'package:flutter/material.dart';
import 'common.dart';
import 'module_monitor.dart';
import 'secret_prompt.dart';

class MonitorPanel extends StatefulWidget {
  const MonitorPanel({super.key, this.forWasm = false});
  final bool forWasm;
  @override
  State<MonitorPanel> createState() => _MonitorPanelState();
}

class _MonitorPanelState extends State<MonitorPanel> {
  final address = TextEditingController();
  MonitorService service = MonitorService.prometheus;
  MonitorGrant? pending;
  bool withToken = false;
  String? error, report;

  @override
  void dispose() {
    pending?.revoke();
    address.dispose();
    super.dispose();
  }

  void reset() {
    error = null;
    report = null;
  }

  void cancel() {
    pending?.revoke();
    setState(() {
      pending = null;
      error = 'Запрос отменён. Уже отправленные данные остаются у сервера.';
    });
  }

  Future<void> read() async {
    if (pending != null) return;
    reset();
    late final MonitorGrant grant;
    try {
      grant = MonitorGrant(service, address.text);
    } on MonitorError catch (e) {
      setState(() => error = e.message);
      return;
    } catch (_) {
      setState(() => error = 'Проверьте адрес сервера.');
      return;
    }
    setState(() => pending = grant);
    try {
      final summary = await grant.read(
        approve: (uri) => confirm(
          context,
          'Разрешить один запрос?',
          '${service.method} $uri${service == MonitorService.zabbix ? "\nproblem.get · только количество открытых проблем триггеров" : ""}\n\n${withToken ? "На следующем шаге укажите токен только для этого сервера." : "Без авторизации."} Перенаправления запрещены.',
          'Разрешить',
        ),
        authorize: withToken
            ? (uri) => showDialog<String>(
                context: context,
                builder: (_) => SecretPrompt(
                  title: 'Передать токен один раз?',
                  destination: 'Получатель\n${uri.origin}',
                  label: 'Bearer-токен',
                ),
              )
            : null,
      );
      if (mounted && pending == grant) {
        report = '$summary\n${DateTime.now().toUtc().toIso8601String()}';
      }
    } catch (e) {
      if (mounted && pending == grant) {
        error = switch (e) {
          MonitorError() => e.message,
          StateError() => 'Запрос отменён.',
          TimeoutException() => 'Сервис не ответил за 10 секунд.',
          _ => 'Проверьте подключение и адрес сервера.',
        };
      }
    } finally {
      grant.revoke();
      if (mounted && pending == grant) setState(() => pending = null);
    }
  }

  @override
  Widget build(BuildContext context) {
    final busy = pending != null;
    return AlertDialog(
      scrollable: true,
      title: const Text('Мониторинг'),
      content: SizedBox(
        width: 510,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            if (widget.forWasm)
              const Padding(
                padding: EdgeInsets.only(bottom: 12),
                child: Text(
                  'Запрос выполнит Rook. В форму WASM можно перенести только сводку и время проверки. Для запуска модуля потребуется отдельное подтверждение.',
                ),
              ),
            SegmentedButton<MonitorService>(
              segments: [
                for (final s in MonitorService.values)
                  ButtonSegment(value: s, label: Text(s.label)),
              ],
              selected: {service},
              onSelectionChanged: busy
                  ? null
                  : (s) => setState(() {
                      reset();
                      service = s.single;
                      address.clear();
                      withToken = service == MonitorService.zabbix;
                    }),
            ),
            const SizedBox(height: 16),
            Text(switch (service) {
              MonitorService.prometheus =>
                'Сколько целей удалось опросить при последнем сборе метрик.',
              MonitorService.grafana =>
                'Проверка соединения Grafana с базой данных.',
              MonitorService.zabbix =>
                'Открытые проблемы триггеров, видимые по токену. Укажите адрес сервера или путь /zabbix.',
            }),
            const SizedBox(height: 16),
            TextField(
              controller: address,
              enabled: !busy,
              autocorrect: false,
              enableSuggestions: false,
              onChanged: (_) => setState(reset),
              decoration: const InputDecoration(
                labelText: 'Адрес сервера',
                hintText: 'https://monitor.example.org',
              ),
            ),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('Разовый Bearer-токен'),
              subtitle: const Text(
                'Только HTTPS. Токен не сохраняется в настройках.',
              ),
              value: withToken,
              onChanged: busy || service == MonitorService.zabbix
                  ? null
                  : (v) => setState(() {
                      reset();
                      withToken = v;
                    }),
            ),
            if (busy) const LinearProgressIndicator(),
            if (error != null)
              Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            if (report != null) SelectableText(report!),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Закрыть'),
        ),
        if (report != null)
          OutlinedButton(
            onPressed: () => Navigator.pop(context, report),
            child: Text(widget.forWasm ? 'В форму WASM' : 'В черновик'),
          ),
        if (busy)
          FilledButton(onPressed: cancel, child: const Text('Отозвать'))
        else
          FilledButton(
            onPressed: address.text.trim().isEmpty ? null : read,
            child: const Text('Проверить'),
          ),
      ],
    );
  }
}
