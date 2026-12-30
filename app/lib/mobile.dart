import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:mobile_scanner/mobile_scanner.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'common.dart';
import 'chats.dart';
import 'phone_files.dart';

const wire = MethodChannel('rook/controller');
const labels = {
  'pending': 'В очереди',
  'queued': 'В очереди',
  'running': 'Выполняется',
  'retry_wait': 'Повтор',
  'completed': 'Готово',
  'cancelled': 'Отменено',
  'paused': 'Пауза',
  'limited': 'Лимит',
  'blocked': 'Остановлено',
};
const live = {'running', 'queued', 'pending', 'retry_wait'};
const attention = {'blocked', 'paused', 'limited'};
bool tracked(Json task) =>
    live.contains(task['status']) || attention.contains(task['status']);
final receiptPattern = RegExp(r'^[0-7][0-9A-HJKMNP-TV-Z]{25}$');

// A null status in an authenticated TaskView is a receipt awaiting dispatch.
// An absent field, unknown status or malformed counter is not confirmation.
String checkedStatus(Json row) {
  final status = row['status'] ?? 'pending';
  if (!row.containsKey('status') || !labels.containsKey(status)) {
    throw const FormatException();
  }
  for (final key in ['tokens', 'iterations']) {
    final v = row[key];
    if (v != null && (v is! int || v < 0)) throw const FormatException();
  }
  return status as String;
}

int now() => DateTime.now().millisecondsSinceEpoch ~/ 1000;

class Scan extends StatefulWidget {
  const Scan({super.key});
  @override
  State<Scan> createState() => _ScanState();
}

class _ScanState extends State<Scan> {
  bool scanned = false;
  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(title: const Text('Подключить ПК')),
    body: SafeArea(
      child: Column(
        children: [
          const Padding(
            padding: EdgeInsets.all(20),
            child: Text('Сканируйте код только со своего компьютера.'),
          ),
          Expanded(
            child: MobileScanner(
              onDetect: (capture) {
                final raw = capture.barcodes.firstOrNull?.rawValue;
                if (raw == null || scanned || !raw.startsWith('{')) return;
                scanned = true;
                Navigator.pop(context, raw);
              },
            ),
          ),
          TextButton(
            onPressed: () async {
              scanned = true;
              final code = await ask(
                context,
                'Код подключения',
                'JSON с компьютера',
                button: 'Далее',
              );
              if (context.mounted && code != null) {
                Navigator.pop(context, code);
              } else {
                scanned = false;
              }
            },
            child: const Text('Ввести код вручную'),
          ),
        ],
      ),
    ),
  );
}

// Keep the entire navigator, including dialogs and live chats, behind the lock.
class OwnerGate extends StatefulWidget {
  const OwnerGate(this.child, {super.key});
  final Widget child;
  @override
  State<OwnerGate> createState() => _OwnerGateState();
}

class _OwnerGateState extends State<OwnerGate> {
  bool unlocked = false, busy = false, ready = false;
  String? failure;

  @override
  void initState() {
    super.initState();
    wire.setMethodCallHandler((call) async {
      if (mounted && call.method == 'locked') {
        FocusManager.instance.primaryFocus?.unfocus();
        setState(() => unlocked = false);
      }
    });
  }

  @override
  void dispose() {
    wire.setMethodCallHandler(null);
    super.dispose();
  }

  Future<bool> authorizeDecision(Json request) async {
    if (!ready || !unlocked || busy) return false;
    setState(() => busy = true);
    try {
      if (await wire.invokeMethod<bool>('authorizeDecision', request) != true) {
        return false;
      }
      // A device credential screen can pause this activity. Only return
      // to the existing navigator after a fresh, still-live Android grant.
      for (
        var i = 0;
        i < 50 &&
            mounted &&
            WidgetsBinding.instance.lifecycleState != AppLifecycleState.resumed;
        i++
      ) {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      }
      if (!mounted ||
          await wire.invokeMethod<bool>('isOpen') != true ||
          !mounted ||
          WidgetsBinding.instance.lifecycleState != AppLifecycleState.resumed) {
        return false;
      }
      setState(() => unlocked = true);
      return true;
    } catch (_) {
      return false;
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> unlock() async {
    if (busy) return;
    setState(() {
      busy = true;
      failure = null;
    });
    try {
      if (await wire.invokeMethod<bool>('unlock') != true || !mounted) return;
      if (!ready) {
        final prefs = SharedPreferencesAsync();
        final stored = await wire.invokeMethod<String>('historyRead');
        final previous = await prefs.getString('hosts');
        final raw = stored ?? previous ?? '[]';
        (jsonDecode(raw) as List).cast<Json>().toList();
        if (previous != null) {
          if (stored == null) {
            await wire.invokeMethod<void>('historyWrite', previous);
            if (await wire.invokeMethod<String>('historyRead') != previous) {
              throw const FormatException();
            }
          }
          await prefs.remove('hosts');
        }
      }
      if (mounted &&
          await wire.invokeMethod<bool>('isOpen') == true &&
          mounted) {
        setState(() {
          ready = true;
          unlocked = true;
        });
      }
    } on PlatformException catch (e) {
      failure = e.message ?? 'Доступ закрыт';
    } catch (_) {
      failure = 'История недоступна. Данные не перезаписаны.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  @override
  Widget build(BuildContext context) => Stack(
    fit: StackFit.expand,
    children: [
      if (ready)
        Offstage(
          offstage: !unlocked,
          child: ExcludeFocus(excluding: !unlocked, child: widget.child),
        ),
      if (!unlocked)
        Material(
          color: bg,
          child: SafeArea(
            child: Center(
              child: Padding(
                padding: const EdgeInsets.all(28),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(Icons.lock_outline, size: 44, color: mint),
                    const SizedBox(height: 18),
                    const Text(
                      'Rook',
                      style: TextStyle(
                        fontSize: 30,
                        fontWeight: FontWeight.bold,
                      ),
                    ),
                    const SizedBox(height: 12),
                    Text(
                      failure ?? 'Подтвердите доступ к компьютерам и задачам.',
                      textAlign: TextAlign.center,
                    ),
                    const SizedBox(height: 24),
                    FilledButton(
                      onPressed: busy ? null : unlock,
                      child: const Text('Открыть Rook'),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
    ],
  );
}

class Mobile extends StatefulWidget {
  const Mobile({super.key});
  @override
  State<Mobile> createState() => _MobileState();
}

// Keep only coarse, local transport observations while the controller is open.
// The daemon response is untrusted data and cannot supply these fields.
class ConnectionCheck {
  final DateTime at;
  final int milliseconds;
  final String route;
  final bool received;

  ConnectionCheck(Object? transport, this.milliseconds, this.received)
    : at = DateTime.now(),
      route = switch (transport) {
        'lan' => 'LAN',
        'direct' => 'Прямой P2P',
        'relay' => 'Ретранслятор',
        'p2p' => 'P2P · путь неизвестен',
        _ => 'Маршрут неизвестен',
      };

  String get summary =>
      '$route · $milliseconds мс · ${received ? "Ответ" : "Сбой"}';
}

class _MobileState extends State<Mobile> {
  final draft = TextEditingController();
  List<Json> hosts = [];
  Json? selected;
  Timer? timer;
  String info = '', pin = '';
  bool loading = true, sending = false, pairing = false;
  final Set<Json> refreshing = {};
  final Set<Json> checking = {};
  final Map<Json, String> receiptState = {};
  @override
  void initState() {
    super.initState();
    load();
    timer = Timer.periodic(const Duration(seconds: 8), (_) {
      if (WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed) {
        refresh();
      }
    });
  }

  @override
  void dispose() {
    timer?.cancel();
    for (final expiry in confirmedAt.values) {
      expiry.cancel();
    }
    draft.dispose();
    super.dispose();
  }

  Future<void> load() async {
    String? raw;
    try {
      raw = await wire.invokeMethod<String>('historyRead');
    } catch (e) {
      if (mounted) setState(() => info = issue(e));
      return;
    }
    if (mounted) {
      setState(() {
        hosts = (jsonDecode(raw ?? '[]') as List).cast<Json>();
        loading = false;
      });
      await refresh();
    }
  }

  Future<void> save() async {
    if (mounted) setState(() {});
    if (loading) throw StateError('История ещё не загружена');
    final scheduled = await wire.invokeMethod<Object?>(
      'historyWrite',
      jsonEncode(hosts),
    );
    if (scheduled == false && mounted) {
      notice(context, 'История сохранена, но фоновая проверка недоступна.');
    }
  }

  final Map<Json, List<ConnectionCheck>> checks = {};

  Json requestArgs(Json h, Json? body, bool overview) => {
    for (final key in ['host', 'port', 'pin', 'id', 'peer', 'remoteOnly'])
      key: h[key],
    'measure': true,
    if (overview) 'overview': true,
    if (body != null) 'body': jsonEncode(body),
  };

  Future<Json> call(
    Json h,
    String method, [
    Json? body,
    bool overview = false,
  ]) async {
    final timer = Stopwatch()..start();
    Object? transport;
    bool received = false;
    try {
      final result = await wire.invokeMethod<Object?>(
        method,
        requestArgs(h, body, overview),
      );
      // Earlier platform bridges returned only the JSON string.
      if (result is Map) transport = result['transport'];
      final raw = result is Map ? result['body'] : result;
      final data = jsonDecode(raw as String) as Json;
      if (body?['op'] == 'file') data['_transport'] = transport;
      received = true;
      return data;
    } on PlatformException catch (error) {
      transport = error.details;
      rethrow;
    } finally {
      if (mounted && hosts.contains(h)) {
        final history = checks.putIfAbsent(h, () => []);
        history.insert(
          0,
          ConnectionCheck(transport, timer.elapsedMilliseconds, received),
        );
        if (history.length > 12) history.removeLast();
        setState(() {});
      }
    }
  }

  String lastConnection(Json host) {
    final recent = checks[host];
    return recent == null || recent.isEmpty ? '' : '\n${recent.first.summary}';
  }

  Future<void> diagnostics(Json host) async {
    final history = List<ConnectionCheck>.of(checks[host] ?? []);
    await showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      useSafeArea: true,
      builder: (context) => FractionallySizedBox(
        heightFactor: .75,
        child: ListView(
          padding: const EdgeInsets.all(20),
          children: [
            Text('Связь с ПК', style: Theme.of(context).textTheme.titleLarge),
            const SizedBox(height: 8),
            const Text(
              'Последние 12 запросов за время работы с приложением. Время включает подключение и ожидание ответа. Ответ ПК не означает, что задача выполнена.',
            ),
            if (history.isEmpty) const Text('Пока нет измерений'),
            for (final row in history)
              ListTile(
                contentPadding: EdgeInsets.zero,
                leading: Icon(
                  row.received
                      ? Icons.check_circle_outline
                      : Icons.error_outline,
                  color: row.received ? mint : Colors.orange,
                ),
                title: Text(row.summary),
                subtitle: Text(row.at.toLocal().toString().substring(11, 19)),
              ),
          ],
        ),
      ),
    );
  }

  Future<void> pair() async {
    final raw = await Navigator.push<String>(
      context,
      MaterialPageRoute(builder: (_) => const Scan()),
    );
    if (raw == null || !mounted) return;
    try {
      final data = parseInvite(raw);
      final address = data['host'] as String;
      final token = data['invite'] as String;
      final fingerprint = hex(base64Url.decode('${token.split(':')[2]}='));
      if (!await confirm(
            context,
            'Подключить компьютер?',
            '$address\n\nПодтвердите, что код получен с вашего компьютера.${networkDisclosure(data['peer'])}',
            'Подключить',
          ) ||
          !mounted) {
        return;
      }
      setState(() {
        pairing = true;
        pin = '';
      });
      final phone = await wire.invokeMethod<String>('pin');
      if (!mounted) return;
      setState(() => pin = phone!);
      final id = await wire.invokeMethod<String>('pair', {
        'host': address,
        'port': data['pairPort'],
        'invite': token,
        'pin': fingerprint,
      });
      if (id == null || !RegExp(r'^[a-f0-9]{32}$').hasMatch(id)) {
        throw Exception('Нет подтверждения от ПК');
      }
      final h = <String, dynamic>{
        'host': address,
        'port': data['port'],
        'pin': fingerprint,
        'id': id,
        'name': data['name'] is String ? data['name'] : address,
        'tasks': [],
        if (data['peer'] != null) 'peer': data['peer'],
      };
      hosts.insert(0, h);
      await save();
      if (mounted) {
        pairing = false;
        open(h);
      }
    } catch (e) {
      if (mounted) {
        notice(context, e is FormatException ? 'Неверный код Rook' : issue(e));
      }
    } finally {
      if (mounted) setState(() => pairing = false);
    }
  }

  void open(Json? h) {
    draft.clear();
    setState(() {
      selectionRevision++;
      selected = h;
      if (h != null) {
        waiting.clear();
        overviewAccess.remove(h);
      }
      taskAccess.remove(h);
      info = '';
    });
    refresh();
  }

  Future<Json> query(Json h, String receipt, dynamic action) async {
    final r = await call(h, 'query', {'receipt': receipt, 'action': action});
    if (r['receipt'] != receipt) {
      throw Exception('Неверный идентификатор ответа');
    }
    return r;
  }

  final Map<Json, String> states = {};
  final Map<Json, List<Json>> agents = {};
  final Map<Json, bool> reportAccess = {};
  final reportBusy = <Json>{};
  final Map<Json, bool> approvalAccess = {};
  final Set<Json> approvalWatches = {};
  final Map<Json, bool> taskAccess = {};
  bool canUseTasks(Json h) => taskAccess[h] == true;
  // Keep the waiting list in Flutter. A queued check is disposable when the
  // owner leaves the dashboard and must not sit ahead of interactive calls.
  final Set<Json> polling = {};
  final Set<Json> waiting = {};
  static const overviewSlots = 3;

  void pumpDashboard() {
    final lifecycle = WidgetsBinding.instance.lifecycleState;
    if (!mounted ||
        selected != null ||
        pairing ||
        ModalRoute.of(context)?.isCurrent == false ||
        (lifecycle != null && lifecycle != AppLifecycleState.resumed)) {
      return;
    }
    while (waiting.isNotEmpty && polling.length < overviewSlots) {
      final host = waiting.first;
      waiting.remove(host);
      if (hosts.contains(host) && polling.add(host)) {
        unawaited(dashboard(host));
      }
    }
  }

  final Map<Json, int> cursor = {};
  final Map<Json, Timer> confirmedAt = {};
  final Map<Json, bool> overviewAccess = {};
  int selectionRevision = 0;

  List<Json> trackedJobs(Json h) =>
      (h['tasks'] as List).cast<Json>().where(tracked).toList();

  bool updateJob(Json job, Json row) {
    final status = checkedStatus(row);
    final tokens = row['tokens'] ?? job['tokens'] ?? 0;
    final steps = row['iterations'] ?? job['steps'] ?? 0;
    final changed =
        job['status'] != status ||
        job['tokens'] != tokens ||
        job['steps'] != steps ||
        job.containsKey('status_unconfirmed');
    job.addAll({'status': status, 'tokens': tokens, 'steps': steps});
    job.remove('status_unconfirmed');
    confirmedAt.remove(job)?.cancel();
    if (tracked(job)) {
      confirmedAt[job] = Timer(const Duration(seconds: 30), () {
        confirmedAt.remove(job);
        if (mounted) setState(() {});
      });
    }
    return changed;
  }

  String taskSummary(Json h) {
    var active = 0, blocked = 0, stale = 0;
    for (final job in trackedJobs(h)) {
      if (!confirmedAt.containsKey(job) || job['status_unconfirmed'] == true) {
        stale++;
      } else if (attention.contains(job['status'])) {
        blocked++;
      } else {
        active++;
      }
    }
    return [
      if (overviewAccess[h] == false) 'Задания отключены',
      if (h['pending'] != null) 'Получение не подтверждено',
      if (h['pending_chat'] != null) 'Проверьте доставку в чатах',
      if (active > 0) 'В работе: $active',
      if (blocked > 0) 'Требуют внимания: $blocked',
      if (stale > 0) 'Статус не подтверждён: $stale',
    ].join(' · ');
  }

  Future<void> dashboard(Json h) async {
    final revision = selectionRevision;
    final jobs = trackedJobs(h)
        .where(
          (job) =>
              job['receipt'] is String &&
              receiptPattern.hasMatch(job['receipt']),
        )
        .toList();
    final offset = cursor[h] ?? 0;
    final batch = <String, Json>{
      for (var i = 0; i < jobs.length && i < 8; i++)
        jobs[(offset + i) % jobs.length]['receipt'] as String:
            jobs[(offset + i) % jobs.length],
    };
    if (jobs.isNotEmpty) cursor[h] = (offset + batch.length) % jobs.length;
    bool current() =>
        mounted &&
        hosts.contains(h) &&
        revision == selectionRevision &&
        selected == null;
    try {
      var r = await call(h, 'sessions', {
        'op': 'list',
        if (batch.isNotEmpty) 'receipts': batch.keys.toList(),
      }, true);
      if (!current()) return;
      if (batch.isNotEmpty && r['error'] == 'invalid') {
        // Old hosts reject unknown list fields. Retry only the read-only chat list.
        r = await call(h, 'sessions', {'op': 'list'}, true);
        if (!current()) return;
      }
      if (r['enabled'] is! bool) throw const FormatException();
      final rows = r['enabled'] == true
          ? (r['items'] as List)
                .cast<Json>()
                .where((e) => e['epoch'] != null)
                .toList()
          : <Json>[];
      final count = r['active'] is int
          ? r['active'].toString()
          : '${rows.length}${rows.length == 16 ? "+" : ""}';
      final waiting =
          r['can_approve'] == true &&
          rows.any((row) => row['pending_approval'] == true);
      agents[h] = rows.take(3).toList();
      states[h] = r['enabled'] == true
          ? 'В сети · активных чатов $count${waiting ? " · требуется решение" : ""}'
          : 'В сети · чаты закрыты';
      if (batch.isNotEmpty) {
        overviewAccess.remove(h);
        if (r['tasks'] == false) {
          overviewAccess[h] = false;
          for (final job in jobs) {
            confirmedAt.remove(job)?.cancel();
          }
        } else if (r['tasks'] == true && r['task_status'] is List) {
          final replies = <String, Json>{};
          for (final row in (r['task_status'] as List).cast<Json>()) {
            final key = row['receipt'];
            if (key is! String ||
                !batch.containsKey(key) ||
                replies.containsKey(key)) {
              throw const FormatException();
            }
            checkedStatus(row);
            replies[key] = row;
          }
          var changed = false;
          for (final entry in batch.entries) {
            final row = replies[entry.key];
            if (row == null) {
              confirmedAt.remove(entry.value)?.cancel();
            } else if (tracked(entry.value)) {
              changed = updateJob(entry.value, row) || changed;
            }
          }
          if (changed) {
            try {
              await save();
            } catch (_) {
              if (current()) {
                states[h] = 'Не удалось сохранить историю на телефоне';
              }
            }
          }
        } else {
          for (final job in batch.values) {
            confirmedAt.remove(job)?.cancel();
          }
        }
      }
    } catch (_) {
      if (!current()) return;
      for (final job in jobs) {
        confirmedAt.remove(job)?.cancel();
      }
      overviewAccess.remove(h);
      agents.remove(h);
      states[h] = 'Нет связи или требуется обновление ПК';
    } finally {
      polling.remove(h);
      if (mounted) setState(() {});
      pumpDashboard();
    }
  }

  Future<void> showChats(Json h) async {
    await Navigator.push(
      context,
      MaterialPageRoute(
        builder: (_) => Chats(
          h['name'],
          (body) => call(h, 'sessions', body),
          authorize: (body) async {
            final gate = context.findAncestorStateOfType<_OwnerGateState>();
            return gate != null &&
                hosts.contains(h) &&
                await gate.authorizeDecision(requestArgs(h, body, false)) &&
                mounted &&
                hosts.contains(h);
          },
          pending: h['pending_chat'] as Json?,
          persist: (previous, next) async {
            if (!mounted ||
                !hosts.contains(h) ||
                h['pending_chat'] != previous) {
              throw StateError('История подключений изменилась');
            }
            void update(Json? value) {
              if (value == null) {
                h.remove('pending_chat');
              } else {
                h['pending_chat'] = value;
              }
            }

            update(next);
            try {
              await save();
            } catch (_) {
              if (h['pending_chat'] == next) update(previous);
              rethrow;
            }
          },
        ),
      ),
    );
    if (mounted && selected == null) {
      if (!polling.contains(h)) waiting.add(h);
      pumpDashboard();
    }
  }

  bool reportWatching(Json h) =>
      h['reportWatch'] is Json && watching(h['reportWatch']);

  Future<void> toggleReports(Json h) async {
    if (!reportBusy.add(h)) return;
    final previous = h['reportWatch'];
    final route = jsonEncode(requestArgs(h, null, false));
    bool current() =>
        mounted &&
        selected == h &&
        hosts.contains(h) &&
        jsonEncode(requestArgs(h, null, false)) == route;
    try {
      if (reportWatching(h)) {
        h.remove('reportWatch');
      } else {
        if (!await confirm(
              context,
              'Уведомлять об отчётах?',
              '${h["name"]} · в течение суток Android будет проверять новые отчёты примерно каждые 15 минут, в том числе при заблокированном экране. Передаются только метки отчётов. Возможны задержки и расход трафика.',
              'Включить на сутки',
            ) ||
            !current()) {
          return;
        }
        if (await wire.invokeMethod<bool>('alertPermission') != true) {
          if (mounted && current()) {
            notice(context, 'Разрешите уведомления и повторите включение.');
          }
          return;
        }
        if (!current()) return;
        final status = await call(h, 'sessions', {'op': 'report_status'});
        if (!mounted || !current()) return;
        final ids = status['markers'];
        if (status.length != 1 ||
            ids is! List ||
            ids.length > 1024 ||
            !ids.every(
              (m) => m is String && RegExp(r'^[a-f0-9]{24}$').hasMatch(m),
            ) ||
            ids.toSet().length != ids.length) {
          notice(context, 'Проверьте доступ к отчётам на компьютере.');
          return;
        }
        h['reportWatch'] = {
          'watchUntil': now() + 86400,
          'id': randomId(),
          'markers': ids,
        };
      }
      try {
        await save();
      } catch (_) {
        if (current()) {
          if (previous == null) {
            h.remove('reportWatch');
          } else {
            h['reportWatch'] = previous;
          }
        }
        rethrow;
      }
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      reportBusy.remove(h);
      if (mounted) setState(() {});
    }
  }

  Future<void> stopMonitor(Json h) async {
    if (await wire.invokeMethod<bool>(
          'stopApprovals',
          requestArgs(h, null, false),
        ) !=
        false) {
      throw StateError('Не удалось остановить проверку');
    }
    approvalWatches.remove(h);
  }

  Future<void> toggleMonitor(Json h) async {
    try {
      if (approvalWatches.contains(h)) {
        await stopMonitor(h);
      } else {
        if (!await confirm(
          context,
          'Проверять запросы до часа?',
          '${h["name"]} · каждые 20 секунд Rook будет проверять, ожидается ли решение, даже при заблокированном экране. Это расходует заряд и трафик. Проверка другого компьютера остановится. Команды и переписка в фоне не запрашиваются.',
          'Включить на час',
        )) {
          return;
        }
        if (!mounted || selected != h) return;
        if (await wire.invokeMethod<bool>('approvalPermission') != true) {
          if (mounted) {
            notice(context, 'Разрешите уведомления и повторите включение.');
          }
          return;
        }
        if (!mounted || selected != h || !hosts.contains(h)) return;
        if (await wire.invokeMethod<bool>(
              'watchApprovals',
              requestArgs(h, null, false),
            ) ==
            true) {
          approvalWatches
            ..clear()
            ..add(h);
        }
      }
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      if (mounted) setState(() {});
    }
  }

  Future<void> network(Json h, {bool reload = false}) async {
    if (reload || h['peer'] == null) {
      if (!await confirm(
        context,
        'Подключение через интернет',
        'Телефон запросит идентификатор через защищённое локальное соединение. После получения проверьте параметры сети.',
        'Получить с ПК',
      )) {
        return;
      }
      try {
        // Never refresh through a cached public route after the host switched to a private relay.
        final data = await call(
          {...h, 'peer': null, 'remoteOnly': false},
          'sessions',
          {'op': 'info'},
        );
        if (!validPeer(data['peer'])) {
          throw Exception(
            'Включите подключение через интернет на ПК и перезапустите доступ.',
          );
        }
        if (!mounted ||
            !await confirm(
              context,
              'Подключить P2P?',
              networkDisclosure(data['peer']).trim(),
              'Подключить',
            )) {
          return;
        }
        await stopMonitor(h);
        h.remove('reportWatch');
        h['peer'] = data['peer'];
        for (final task in trackedJobs(h)) {
          task.remove('watchUntil');
        }
        await save();
      } catch (e) {
        if (mounted) notice(context, issue(e));
      }
    } else {
      final choice = await showDialog<String>(
        context: context,
        builder: (c) => SimpleDialog(
          title: Text(relayOf(h['peer']) ?? 'Подключение'),
          children: [
            for (final v in [
              'Сначала локальная сеть',
              'Только P2P',
              'Только локальная сеть',
              'Обновить с ПК по локальной сети',
            ])
              SimpleDialogOption(
                onPressed: () => Navigator.pop(c, v),
                child: Text(v),
              ),
          ],
        ),
      );
      if (choice == null) return;
      if (choice == 'Обновить с ПК по локальной сети') {
        if (mounted) await network(h, reload: true);
        return;
      }
      try {
        await stopMonitor(h);
      } catch (e) {
        if (mounted) notice(context, issue(e));
        return;
      }
      if (!mounted || selected != h) return;
      h.remove('reportWatch');
      if (choice == 'Только локальная сеть') h.remove('peer');
      h['remoteOnly'] = choice == 'Только P2P';
      for (final task in trackedJobs(h)) {
        task.remove('watchUntil');
      }
      await save();
    }
    await refresh();
  }

  Future<void> refresh() async {
    final h = selected;
    if (!mounted || pairing || ModalRoute.of(context)?.isCurrent == false) {
      return;
    }
    if (h == null) {
      for (final host in hosts) {
        if (!polling.contains(host)) waiting.add(host);
      }
      pumpDashboard();
      return;
    }
    if (!refreshing.add(h)) return;
    try {
      final access = await call(h, 'sessions', {'op': 'info'});
      if (!mounted || selected != h) return;
      reportAccess[h] =
          access['report_alerts'] == true && access['enabled'] == true;
      if (h.containsKey('reportWatch') &&
          (!reportWatching(h) ||
              access['enabled'] == false ||
              access['report_alerts'] == false)) {
        h.remove('reportWatch');
        await save();
        if (!mounted || selected != h) return;
      }
      approvalAccess[h] = access['approval_alerts'] == true;
      if (approvalAccess[h] == true || approvalWatches.contains(h)) {
        final active = await wire.invokeMethod<bool>(
          'watchingApprovals',
          requestArgs(h, null, false),
        );
        if (!mounted || selected != h) return;
        if (active == true) {
          approvalWatches.add(h);
        } else {
          approvalWatches.remove(h);
        }
      }
      // Previous hosts did not have separate task permissions.
      taskAccess[h] =
          access['tasks'] == true ||
          (!access.containsKey('tasks') && access['enabled'] is bool);
      if (!canUseTasks(h)) {
        for (final job in trackedJobs(h)) {
          confirmedAt.remove(job)?.cancel();
        }
        receiptState.remove(h);
        info = 'В сети · задания отключены на ПК';
        return;
      }
      if (h['pending'] case final Json pending) {
        if (!sending) {
          if (access['receipt_lookup'] == true) {
            await recover(h, pending);
          } else {
            receiptState[h] =
                'ПК не поддерживает проверку получения. Проверьте задание на ПК.';
          }
        }
      }
      if (!mounted || selected != h) return;
      final jobs = trackedJobs(h);
      var failed = 0;
      for (final t in jobs) {
        if (selected != h) break;
        try {
          final r = await query(h, t['receipt'], 'status');
          if (!mounted || selected != h || !tracked(t)) continue;
          updateJob(t, r);
        } catch (_) {
          if (!mounted || selected != h || !tracked(t)) continue;
          t['status_unconfirmed'] = true;
          failed++;
        }
      }
      if (selected == h) {
        info = failed == 0
            ? 'В сети'
            : 'В сети · без обновления статуса: $failed';
      }
      if (jobs.isNotEmpty) await save();
    } catch (e) {
      if (selected == h) {
        taskAccess.remove(h);
        for (final job in trackedJobs(h)) {
          confirmedAt.remove(job)?.cancel();
        }
        info = issue(e);
      }
    } finally {
      refreshing.remove(h);
      if (mounted) setState(() {});
    }
  }

  // A lookup is strictly read-only, even for an expired submission. A missing
  // receipt is ambiguous: an operator may have removed it, or the original
  // submission may still be in flight.
  Future<void> recover(Json h, Json pending) async {
    if (!checking.add(h)) return;
    setState(() => receiptState[h] = 'Проверяю получение на ПК…');
    try {
      final r = await call(h, 'query', {
        'request_id': pending['request_id'],
        'expires_at': pending['expires_at'],
      });
      if (!mounted || !hosts.contains(h) || h['pending'] != pending) return;
      if (r['request_id'] != pending['request_id'] ||
          r['expires_at'] != pending['expires_at'] ||
          !r.containsKey('receipt')) {
        throw const FormatException('Ответ не соответствует запросу');
      }
      if (r['receipt'] == null) {
        receiptState[h] =
            'Запись не найдена. Перед новой отправкой проверьте задание на ПК.';
        return;
      }
      await accept(h, pending, r['receipt']);
      if (mounted && selected == h) {
        notice(
          context,
          'Задание найдено на ПК. Повторная отправка не потребовалась.',
        );
      }
    } catch (e) {
      if (mounted && hosts.contains(h)) {
        if (h['pending'] == pending) {
          receiptState[h] = 'Не удалось подтвердить получение. ${issue(e)}';
        } else if (selected == h) {
          notice(
            context,
            'Задание принято, но сохранение истории не подтверждено.',
          );
        }
      }
    } finally {
      checking.remove(h);
      if (mounted) setState(() {});
    }
  }

  Future<void> accept(Json h, Json body, dynamic receipt) async {
    if (receipt is! String || !receiptPattern.hasMatch(receipt)) {
      throw const FormatException('Неверный номер задания');
    }
    if (!mounted || !hosts.contains(h) || h['pending'] != body) return;
    final jobs = (h['tasks'] as List).cast<Json>();
    final existing = jobs.where((t) => t['receipt'] == receipt).firstOrNull;
    if (existing != null &&
        (existing['text'] != body['text'] ||
            (existing['request_id'] != null &&
                existing['request_id'] != body['request_id']))) {
      throw const FormatException('Номер уже относится к другому заданию');
    }
    if (existing == null) {
      jobs.insert(0, {
        'receipt': receipt,
        'request_id': body['request_id'],
        'text': body['text'],
        'status': 'pending',
      });
    }
    receiptState.remove(h);
    h.remove('pending');
    if (selected == h && draft.text.trim() == body['text']) draft.clear();
    await save();
  }

  Future<void> editPending(Json h) async {
    final pending = h['pending'] as Json?;
    if (pending == null || checking.contains(h) || sending) return;
    final edit = await confirm(
      context,
      'Создать новый запрос?',
      'ПК мог принять прежний запрос. Проверьте его на компьютере. Возврат в черновик прекратит проверку, а новая отправка может повторить работу.',
      'Вернуть в черновик',
    );
    if (!edit ||
        !mounted ||
        selected != h ||
        h['pending'] != pending ||
        checking.contains(h) ||
        sending) {
      return;
    }
    draft.text = pending['text'];
    h.remove('pending');
    receiptState.remove(h);
    try {
      await save();
    } catch (e) {
      if (mounted && hosts.contains(h) && h['pending'] == null) {
        setState(() => h['pending'] = pending);
        notice(context, issue(e));
      }
    }
  }

  Future<void> submit({bool retry = false}) async {
    final h = selected!;
    if (sending ||
        checking.contains(h) ||
        !canUseTasks(h) ||
        retry != (h['pending'] != null)) {
      return;
    }
    if (!retry) {
      final text = draft.text.trim();
      if (text.isEmpty) return;
      if (utf8.encode(text).length > 16384) {
        notice(context, 'Максимум 16 КиБ');
        return;
      }
      h['pending'] = {
        'request_id': randomId(),
        'expires_at': now() + 110,
        'text': text,
      };
    }
    setState(() => sending = true);
    try {
      await save();
      if (!mounted || !hosts.contains(h)) return;
      final body = h['pending'] as Json;
      if (body['expires_at'] <= now()) {
        throw Exception(
          'Срок запроса истёк. Проверьте выполнение на ПК перед новой отправкой.',
        );
      }
      final r = await call(h, 'submit', body);
      await accept(h, body, r['receipt']);
      await refresh();
    } catch (e) {
      if (mounted) notice(context, issue(e));
    } finally {
      if (mounted) setState(() => sending = false);
    }
  }

  Future<void> result(Json h, Json t) async {
    final buf = StringBuffer();
    String? source;
    int? total;
    int at = 0;
    try {
      while (mounted && h == selected) {
        final r = await query(h, t['receipt'], {
          'result': {'offset': at, 'source': source},
        });
        final page = r['page'] as Json;
        source ??= page['source'];
        total ??= page['total_bytes'];
        final text = page['text'] as String;
        final n = utf8.encode(text).length;
        if (source == null ||
            source != page['source'] ||
            total == null ||
            total != page['total_bytes'] ||
            total > 8388608 ||
            page['offset'] != at ||
            n > 4096 ||
            at + n > total ||
            page['next_offset'] != (at + n == total ? null : at + n) ||
            n == 0 && at < total) {
          throw Exception('Результат изменился');
        }
        buf.write(text);
        at += n;
        if (at == total) break;
      }
      if (!mounted || h != selected) return;
      final answer = buf.toString();
      await Navigator.push(
        context,
        MaterialPageRoute(
          builder: (c) => Scaffold(
            appBar: AppBar(
              title: const Text('Результат'),
              actions: [
                IconButton(
                  onPressed: () =>
                      Clipboard.setData(ClipboardData(text: answer)),
                  icon: const Icon(Icons.copy),
                ),
              ],
            ),
            body: SafeArea(
              child: SingleChildScrollView(
                padding: const EdgeInsets.all(20),
                child: SelectableText(answer.isEmpty ? 'Пустой ответ' : answer),
              ),
            ),
          ),
        ),
      );
    } catch (e) {
      if (mounted) notice(context, issue(e));
    }
  }

  Future<void> cancel(Json h, Json t) async {
    if (!await confirm(context, 'Отменить задачу?', t['text'], 'Остановить')) {
      return;
    }
    try {
      final r = await query(h, t['receipt'], 'cancel');
      updateJob(t, r);
      await save();
    } catch (e) {
      if (mounted) notice(context, issue(e));
    }
  }

  bool watching(Json t) => t['watchUntil'] is int && t['watchUntil'] > now();

  bool canWatch(Json h, Json t) =>
      canUseTasks(h) &&
      confirmedAt.containsKey(t) &&
      t['status_unconfirmed'] != true &&
      t['receipt'] is String &&
      receiptPattern.hasMatch(t['receipt']);

  Future<void> toggleAlert(Json h, Json t) async {
    final enabled = watching(t);
    if (!await confirm(
      context,
      enabled ? 'Выключить уведомления?' : 'Уведомления о задании',
      enabled
          ? 'Фоновая проверка этого задания прекратится.'
          : 'На 24 часа разрешить проверку статуса в фоне, включая время блокировки Rook? Android проверяет примерно раз в 15 минут или реже. В уведомлениях нет текста задания.',
      enabled ? 'Выключить' : 'Включить на 24 часа',
    )) {
      return;
    }
    if (!mounted || selected != h || !tracked(t)) return;
    try {
      if (!enabled) {
        final allowed = await wire.invokeMethod<bool>('alertPermission');
        if (!mounted || selected != h || !tracked(t)) return;
        if (allowed != true) {
          notice(
            context,
            'После выдачи разрешения включите наблюдение повторно.',
          );
          return;
        }
        if (!canWatch(h, t)) {
          notice(context, 'Обновите статус задания и повторите попытку.');
          return;
        }
      }
      final previous = t['watchUntil'];
      if (enabled) {
        t.remove('watchUntil');
      } else {
        t['watchUntil'] = now() + 86400;
      }
      try {
        await save();
      } catch (_) {
        if (previous == null) {
          t.remove('watchUntil');
        } else {
          t['watchUntil'] = previous;
        }
        rethrow;
      }
    } catch (e) {
      if (mounted) {
        setState(() {});
        notice(context, issue(e));
      }
    }
  }

  Widget task(Json h, Json t) {
    final s = t['status'];
    return Card(
      margin: const EdgeInsets.only(bottom: 12),
      color: panel,
      child: Padding(
        padding: const EdgeInsets.all(18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(
              labels[s] ?? s,
              style: TextStyle(
                color: s == 'completed' ? mint : dim,
                fontWeight: FontWeight.w600,
              ),
            ),
            const SizedBox(height: 10),
            if (t['status_unconfirmed'] == true ||
                (tracked(t) &&
                    (!canUseTasks(h) || !confirmedAt.containsKey(t))))
              const Text('Показан последний известный статус'),
            SelectableText(t['text'], style: const TextStyle(fontSize: 16)),
            const SizedBox(height: 10),
            Wrap(
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  '${t['steps'] ?? 0} шагов · ${t['tokens'] ?? 0} токенов',
                  style: const TextStyle(color: dim),
                ),
                if (tracked(t) && (watching(t) || canWatch(h, t)))
                  IconButton(
                    tooltip: watching(t)
                        ? 'Выключить уведомления'
                        : 'Уведомления о задании',
                    icon: Icon(
                      watching(t)
                          ? Icons.notifications_active_outlined
                          : Icons.notifications_none,
                    ),
                    onPressed: () => toggleAlert(h, t),
                  ),
                if (canUseTasks(h) && s == 'completed')
                  TextButton(
                    onPressed: () => result(h, t),
                    child: const Text('Результат'),
                  ),
                if (canUseTasks(h) && s != 'completed' && s != 'cancelled')
                  TextButton(
                    onPressed: () => cancel(h, t),
                    child: const Text('Отменить'),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  Future<void> edit(Json h) async {
    final addr = await ask(
      context,
      'Адрес компьютера',
      'IPv4:порт',
      initial: '${h['host']}:${h['port']}',
      info: 'Сертификат остаётся закреплённым за этим ПК.',
    );
    if (!mounted || addr == null) return;
    final parts = addr.split(':');
    final port = int.tryParse(parts.last);
    if (parts.length != 2 ||
        !validIP(parts.first) ||
        port == null ||
        port < 1 ||
        port > 65535) {
      notice(context, 'Проверьте адрес');
      return;
    }
    if (approvalWatches.contains(h)) {
      try {
        await stopMonitor(h);
      } catch (e) {
        if (mounted) notice(context, issue(e));
        return;
      }
    }
    if (!mounted || !hosts.contains(h)) return;
    h.remove('reportWatch');
    h['host'] = parts.first;
    for (final task in trackedJobs(h)) {
      task.remove('watchUntil');
    }
    h['port'] = port;
    await save();
    refresh();
  }

  @override
  Widget build(BuildContext context) {
    final h = selected;
    if (pairing) {
      return Scaffold(
        body: SafeArea(
          child: ListView(
            padding: const EdgeInsets.all(28),
            children: [
              brand(),
              const SizedBox(height: 52),
              const Text(
                'Подтвердите на ПК',
                style: TextStyle(fontSize: 26, fontWeight: FontWeight.bold),
              ),
              const SizedBox(height: 16),
              const Text(
                'Сверьте отпечаток телефона и введите последние 8 символов на компьютере.',
              ),
              const SizedBox(height: 24),
              Text(
                pin,
                style: const TextStyle(fontFamily: 'monospace', color: dim),
              ),
              if (pin.length >= 8)
                Text(
                  pin.substring(pin.length - 8),
                  style: const TextStyle(
                    fontSize: 36,
                    color: mint,
                    letterSpacing: 3,
                  ),
                ),
              const SizedBox(height: 26),
              const LinearProgressIndicator(),
            ],
          ),
        ),
      );
    }
    if (loading) {
      return Scaffold(
        body: Center(
          child: info.isEmpty
              ? const CircularProgressIndicator()
              : TextButton(onPressed: load, child: Text('$info · Повторить')),
        ),
      );
    }
    if (h == null) {
      return Scaffold(
        appBar: AppBar(title: brand()),
        body: SafeArea(
          child: Padding(
            padding: const EdgeInsets.all(20),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const Text(
                  'Мои компьютеры',
                  style: TextStyle(fontSize: 26, fontWeight: FontWeight.bold),
                ),
                const SizedBox(height: 18),
                if (loading) const LinearProgressIndicator(),
                Expanded(
                  child: hosts.isEmpty
                      ? const Center(
                          child: Column(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Icon(
                                Icons.devices_rounded,
                                size: 64,
                                color: mint,
                              ),
                              SizedBox(height: 24),
                              Text(
                                'Подключите Rook Desktop',
                                style: TextStyle(
                                  fontSize: 19,
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                              SizedBox(height: 10),
                              Text(
                                'Откройте «Телефон» на компьютере и отсканируйте QR-код. Для первого подключения используйте общую сеть Wi-Fi.',
                                textAlign: TextAlign.center,
                                style: TextStyle(color: dim),
                              ),
                            ],
                          ),
                        )
                      : ListView(
                          children: [
                            for (final host in hosts)
                              Card(
                                child: Column(
                                  children: [
                                    ListTile(
                                      leading: const Icon(
                                        Icons.desktop_windows_outlined,
                                        color: mint,
                                      ),
                                      title: Text(host['name']),
                                      subtitle: Text(
                                        "${host['host']} · ${host['tasks'].length} задач\n${states[host] ?? 'Проверка связи…'}${lastConnection(host)}",
                                      ),
                                      onTap: () => open(host),
                                      trailing: IconButton(
                                        icon: const Icon(Icons.link_off),
                                        onPressed: () async {
                                          if (await confirm(
                                            context,
                                            'Забыть компьютер?',
                                            'История задач на телефоне будет удалена. Для отзыва доступа удалите устройство на ПК.',
                                            'Забыть',
                                          )) {
                                            try {
                                              await stopMonitor(host);
                                            } catch (e) {
                                              if (mounted) {
                                                notice(this.context, issue(e));
                                              }
                                              return;
                                            }
                                            if (!mounted) return;
                                            approvalAccess.remove(host);
                                            reportAccess.remove(host);
                                            hosts.remove(host);
                                            waiting.remove(host);
                                            cursor.remove(host);
                                            overviewAccess.remove(host);
                                            for (final job
                                                in (host['tasks'] as List)
                                                    .cast<Json>()) {
                                              confirmedAt.remove(job)?.cancel();
                                            }
                                            states.remove(host);
                                            checks.remove(host);
                                            agents.remove(host);
                                            taskAccess.remove(host);
                                            receiptState.remove(host);
                                            await save();
                                          }
                                        },
                                      ),
                                    ),
                                    if (taskSummary(host) case final summary
                                        when summary.isNotEmpty)
                                      Padding(
                                        padding: const EdgeInsets.fromLTRB(
                                          16,
                                          0,
                                          16,
                                          12,
                                        ),
                                        child: Align(
                                          alignment: Alignment.centerLeft,
                                          child: Text(summary),
                                        ),
                                      ),
                                    for (final row
                                        in agents[host] ?? const <Json>[])
                                      ListTile(
                                        dense: true,
                                        leading: const Icon(
                                          Icons.bolt_outlined,
                                          color: mint,
                                        ),
                                        title: Text(
                                          [
                                                row['agent'],
                                                row['model'],
                                                row['title'],
                                              ]
                                              .whereType<String>()
                                              .where((v) => v.isNotEmpty)
                                              .join(' · '),
                                          maxLines: 2,
                                          overflow: TextOverflow.ellipsis,
                                        ),
                                        subtitle: Text(activityLine(row)),
                                        onTap: () => showChats(host),
                                      ),
                                    if (agents[host]?.isNotEmpty == true)
                                      TextButton(
                                        onPressed: () => showChats(host),
                                        child: const Text(
                                          'Все чаты компьютера',
                                        ),
                                      ),
                                  ],
                                ),
                              ),
                          ],
                        ),
                ),
                FilledButton.icon(
                  onPressed: pair,
                  icon: const Icon(Icons.qr_code_scanner),
                  label: const Text('Подключить компьютер'),
                ),
              ],
            ),
          ),
        ),
      );
    }
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (did, _) {
        if (!did) open(null);
      },
      child: Scaffold(
        appBar: AppBar(
          leading: BackButton(onPressed: () => open(null)),
          title: Text(h['name']),
          actions: [
            IconButton(
              tooltip: 'Отправить файл на ПК',
              icon: const Icon(Icons.attach_file),
              onPressed: () => Navigator.push(
                context,
                MaterialPageRoute(
                  builder: (_) => PhoneFiles(
                    h['name'],
                    h['id'],
                    (body) => call(
                      h,
                      body['op'] == 'file' && body['data'] != ''
                          ? 'fileBatch'
                          : 'sessions',
                      body,
                    ),
                  ),
                ),
              ),
            ),
            IconButton(
              tooltip: 'История соединений',
              onPressed: () => diagnostics(h),
              icon: const Icon(Icons.network_check),
            ),
            IconButton(
              onPressed: () => edit(h),
              icon: const Icon(Icons.settings_outlined),
            ),
            IconButton(onPressed: refresh, icon: const Icon(Icons.refresh)),
          ],
        ),
        body: SafeArea(
          child: Column(
            children: [
              ListTile(
                title: Text(
                  info.isEmpty ? 'Подключение…' : info,
                  style: TextStyle(
                    color: info == 'В сети' ? mint : dim,
                    fontSize: 14,
                  ),
                ),
                subtitle: Text(
                  "${h['host']}:${h['port']} · ${h['peer'] == null
                      ? 'LAN'
                      : relayOf(h['peer']) != null
                      ? 'Свой ретранслятор · ${relayOf(h['peer'])}'
                      : h['remoteOnly'] == true
                      ? 'P2P'
                      : 'LAN / P2P'}${lastConnection(h)}",
                ),
                trailing: IconButton(
                  tooltip: 'Подключение через интернет',
                  icon: const Icon(Icons.public),
                  onPressed: () => network(h),
                ),
              ),
              OutlinedButton.icon(
                icon: const Icon(Icons.forum_outlined),
                label: const Text('Агенты и чаты'),
                onPressed: () => showChats(h),
              ),
              if (approvalAccess[h] == true || approvalWatches.contains(h))
                TextButton.icon(
                  icon: Icon(
                    approvalWatches.contains(h)
                        ? Icons.notifications_active
                        : Icons.notifications_outlined,
                  ),
                  label: Text(
                    approvalWatches.contains(h)
                        ? 'Остановить проверку разрешений'
                        : 'Уведомлять о разрешениях · 1 ч',
                  ),
                  onPressed: () => toggleMonitor(h),
                ),
              Expanded(
                child: RefreshIndicator(
                  onRefresh: refresh,
                  child: ListView(
                    padding: const EdgeInsets.all(16),
                    children: [
                      if (reportAccess[h] == true || reportWatching(h))
                        TextButton.icon(
                          icon: const Icon(Icons.event_note),
                          label: Text(
                            reportWatching(h)
                                ? 'Отключить уведомления об отчётах'
                                : 'Уведомлять об отчётах · 24 ч',
                          ),
                          onPressed: reportBusy.contains(h)
                              ? null
                              : () => toggleReports(h),
                        ),
                      if (taskAccess[h] == false)
                        const Text(
                          'Доступ к заданиям можно включить на ПК в разделе «Телефоны». Ниже сохранена локальная история.',
                        )
                      else if (h['tasks'].isEmpty)
                        const Text(
                          'Здесь появятся задачи, отправленные с этого телефона.',
                          style: TextStyle(color: dim),
                        ),
                      for (final t in h['tasks']) task(h, t),
                    ],
                  ),
                ),
              ),
              if (h['pending'] != null && !sending)
                ListTile(
                  title: const Text('Получение не подтверждено'),
                  subtitle: Text(receiptState[h] ?? 'Ожидание проверки на ПК.'),
                  trailing: Wrap(
                    children: [
                      if (h['pending']['expires_at'] > now())
                        IconButton(
                          tooltip: 'Повторить тот же запрос',
                          onPressed: canUseTasks(h) && !checking.contains(h)
                              ? () => submit(retry: true)
                              : null,
                          icon: const Icon(Icons.replay),
                        ),
                      IconButton(
                        tooltip: 'Вернуть в черновик',
                        onPressed: checking.contains(h)
                            ? null
                            : () => editPending(h),
                        icon: const Icon(Icons.edit),
                      ),
                    ],
                  ),
                ),
              if (canUseTasks(h) && (h['pending'] == null || sending))
                Compose(
                  draft,
                  () => submit(),
                  busy: sending || h['pending'] != null,
                ),
            ],
          ),
        ),
      ),
    );
  }
}
