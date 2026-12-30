import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;
import 'package:qr_flutter/qr_flutter.dart';
import 'common.dart';
import 'device_jobs.dart';
import 'revokers.dart';

final runtime = path.join(
  File(Platform.resolvedExecutable).parent.path,
  'runtime',
);
String bin(String name) => path.join(
  Platform.environment['ROOK_BIN'] ?? path.join(runtime, 'bin'),
  '$name.exe',
);
Stream<String> lines(Stream<List<int>> s) => s
    .transform(const Utf8Decoder(allowMalformed: true))
    .transform(const LineSplitter());
Future<String> runCli(
  List<String> args, {
  String name = 'rook',
  String? input,
}) async {
  final p = await Process.start(bin(name), args);
  final err = lines(p.stderr).join('\n'), out = lines(p.stdout).join('\n');
  if (input != null) p.stdin.writeln(input);
  await p.stdin.close();
  final code = await p.exitCode;
  if (code != 0) {
    throw Exception((await err).split('Stack backtrace:').first.trim());
  }
  return await out;
}

Future<Json?> status() async {
  final data = jsonDecode(await runCli(['--json', 'daemon', 'status']));
  if (data['base'] == null) return null;
  final uri = Uri.parse(data['base']);
  if (uri.scheme != 'http' ||
      uri.host != '127.0.0.1' ||
      uri.userInfo.isNotEmpty) {
    throw Exception('Нужен локальный Rook на 127.0.0.1');
  }
  return data;
}

class Host extends StatefulWidget {
  const Host(this.dir, {super.key});
  final String dir;
  @override
  State<Host> createState() => _HostState();
}

class _HostState extends State<Host> {
  String? ip, route;
  String error = '', config = '', inbox = '';
  List<String> ips = [];
  List<Json> routes = [], devices = [];
  bool busy = false, loaded = false;
  static String? listening, peer, sharedRoute;
  static bool internet = false;
  String device = '', fileDevice = '';
  bool canStop = false, canContinue = false, canApprove = false;
  Iterable<Json> get candidates => devices.where((d) => d['route'] == route);
  String? get chats => device.isEmpty
      ? null
      : '$route · $device · просмотр${canStop ? " · остановка" : ""}${canContinue ? " · продолжение" : ""}${canApprove ? " · подтверждения" : ""}';
  String? get selection => device.isEmpty && fileDevice.isEmpty
      ? null
      : [
          if (chats != null) 'Чаты $chats',
          if (fileDevice.isNotEmpty) 'Приём файлов · $fileDevice',
        ].join(' · ');
  bool startup = false;
  static String bootstrap = '', relay = '';
  static List<String> started = [];
  static const runKey = r'HKCU\Software\Microsoft\Windows\CurrentVersion\Run';
  String get regExe =>
      path.join(Platform.environment['SystemRoot']!, 'System32', 'reg.exe');
  List<String> options() => [
    ip!,
    if (internet) (relay.isEmpty ? '--internet' : '--relay=$relay'),
    if (device.isNotEmpty) '--chat-device=$device',
    if (device.isNotEmpty && canStop) '--stop-chats',
    if (device.isNotEmpty && canContinue) '--continue-chats',
    if (device.isNotEmpty && canApprove) '--chat-approvals',
    if (fileDevice.isNotEmpty) '--file-device=$fileDevice',
    if (internet && relay.isEmpty && bootstrap.isNotEmpty)
      '--bootstrap=$bootstrap',
  ];
  Future<void> autorun(bool enabled) async {
    if (enabled &&
        started.any((v) => !RegExp(r'^[a-zA-Z0-9:=_./-]+$').hasMatch(v))) {
      throw Exception('Проверьте маршрут и адрес');
    }
    final value =
        '"${bin('rook-bridge')}" ${started.where((v) => !v.startsWith('--chat-device=') && !v.endsWith('-chats') && v != '--chat-approvals' && !v.startsWith('--file-device=')).join(' ')} --logon';
    if (enabled && value.length > 259) {
      throw Exception('Слишком длинный путь для автозапуска');
    }
    final result = await Process.run(regExe, [
      enabled ? 'add' : 'delete',
      runKey,
      '/v',
      'RookPhoneBridge',
      if (enabled) ...['/t', 'REG_SZ', '/d', value],
      '/f',
    ]);
    if (result.exitCode != 0) throw Exception('Не удалось изменить автозапуск');
    startup = enabled;
  }

  Future<void> pickRelay() async {
    final value = await ask(
      context,
      'Свой ретранслятор iroh',
      'https://relay.example.org:443',
      initial: relay,
      info:
          'Укажите HTTPS-адрес без пути. Оставьте поле пустым для возврата к публичной сети.',
    );
    if (value == null) return;
    if (value.isNotEmpty && !validRelay(value)) {
      throw Exception('Укажите HTTPS-адрес сервера iroh без пути и параметров');
    }
    relay = value;
  }

  Future<void> pickBootstrap() async {
    final v = await ask(
      context,
      'Узел Mainline',
      'IPv4:порт',
      initial: bootstrap,
      info:
          'Оставьте пустым для публичных узлов. Используйте доверенный адрес.',
    );
    if (v == null) return;
    final a = v.split(':');
    final port = int.tryParse(a.last) ?? 0;
    if (v.isNotEmpty &&
        (a.length != 2 ||
            !validIP(a.first) ||
            port < 1 ||
            port > 65535 ||
            port.toString() != a.last)) {
      throw Exception('Укажите IPv4:порт');
    }
    bootstrap = v;
  }

  Future<void> checkUdp() async {
    final s = await runCli(['stun'], name: 'rook-bridge');
    if (mounted) {
      notice(
        context,
        s.trim() == 'mapped'
            ? 'STUN доступен, NAT изменяет порт'
            : 'STUN доступен, порт сохранён',
      );
    }
  }

  Future<void> jobs(String id) async {
    await showDialog<void>(
      context: context,
      builder: (_) => DeviceJobs(
        id,
        (request) async =>
            jsonDecode(
                  await runCli([
                    '-C',
                    widget.dir,
                    'events',
                    jsonEncode(request),
                  ]),
                )
                as Json,
      ),
    );
  }

  Future<void> activity() async {
    final data = jsonDecode(
      await runCli(['--json', 'devices', 'activity', '--limit', '256']),
    );
    final entries = (data['activity'] as List).cast<Json>();
    if (!mounted) return;
    const actions = {
      'pair': 'Подключение устройства',
      'revoke': 'Отзыв доступа',
      'peer_revoke': 'Отзыв с доверенного ПК',
      'tasks_enabled': 'Задания разрешены',
      'tasks_disabled': 'Задания отключены',
      'task_submit': 'Отправка задания',
      'task_cancel': 'Отмена задания',
      'task_result': 'Чтение результата',
      'chat_read': 'Чтение ответа',
      'chat_continue': 'Продолжение чата',
      'chat_stop': 'Остановка чата',
      'chat_review': 'Просмотр запроса разрешения',
      'chat_allow_once': 'Разрешение одного действия',
      'file_received': 'Приём файла',
      'chat_deny': 'Отказ в действии',
    };
    await showDialog<void>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('Журнал устройств'),
        content: SizedBox(
          width: 560,
          height: 430,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              const Text(
                'До 256 последних событий на этом ПК. Автоматические обновления статуса пропущены.',
                style: TextStyle(color: dim),
              ),
              const SizedBox(height: 12),
              if (entries.isEmpty) const Text('Событий пока нет.'),
              Expanded(
                child: ListView.builder(
                  itemCount: entries.length,
                  itemBuilder: (_, index) {
                    final entry = entries[index];
                    final ok = entry['ok'] == true;
                    final time = DateTime.fromMillisecondsSinceEpoch(
                      (entry['time'] as int) * 1000,
                    ).toString().split('.').first;
                    return ListTile(
                      contentPadding: EdgeInsets.zero,
                      leading: Icon(
                        ok ? Icons.check_circle_outline : Icons.error_outline,
                        color: ok ? mint : Colors.orange,
                      ),
                      title: Text(actions[entry['action']] ?? 'Событие'),
                      trailing: IconButton(
                        tooltip: 'Задания этой регистрации',
                        icon: const Icon(Icons.checklist),
                        onPressed: () => jobs(entry['device']),
                      ),
                      subtitle: SelectableText(
                        "$time · ${ok ? 'Успешно' : 'Отказ или ошибка'}\n${entry['device']}",
                      ),
                    );
                  },
                ),
              ),
            ],
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(ctx),
            child: const Text('Закрыть'),
          ),
        ],
      ),
    );
  }

  Future<void> guard(Future<void> Function() task) async {
    setState(() {
      busy = true;
      error = '';
    });
    try {
      await task();
    } catch (e) {
      if (mounted) error = issue(e);
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  @override
  void initState() {
    super.initState();
    guard(load);
  }

  Future<void> load() async {
    startup =
        (await Process.run(regExe, [
          'query',
          runKey,
          '/v',
          'RookPhoneBridge',
        ])).exitCode ==
        0;
    ips = (await NetworkInterface.list(type: InternetAddressType.IPv4))
        .expand((e) => e.addresses)
        .map((a) => a.address)
        .where(validIP)
        .toSet()
        .toList();
    if (!ips.contains(ip)) {
      ip = ips.contains(listening) ? listening : ips.firstOrNull;
    }
    devices =
        (jsonDecode(await runCli(['--json', 'devices', 'list']))['devices']
                as List)
            .cast<Json>();
    final data = jsonDecode(await runCli(['routes'], name: 'rook_link'));
    config = data['path'];
    inbox = data['inbox'] as String? ?? '';
    routes = (data['routes'] as List).cast<Json>();
    if (!routes.any((r) => r['route'] == route)) {
      route = routes.firstOrNull?['route'];
    }
    if (!candidates.any((d) => d['id'] == fileDevice)) fileDevice = '';
    if (!candidates.any((d) => d['id'] == device)) {
      device = '';
      canStop = canContinue = canApprove = false;
    }
    loaded = true;
  }

  Future<void> setup() async {
    if (!await confirm(
      context,
      'Разрешить задания для проекта?',
      'В $config будет добавлен маршрут phone для ${widget.dir}. Доступ к заданиям включается отдельно для каждого телефона. Автономное выполнение отключено.',
      'Создать маршрут',
    )) {
      return;
    }
    await runCli(['setup', widget.dir], name: 'rook_link', input: randomId(32));
    await load();
  }

  Future<void> service({bool stop = false}) async {
    final st = await status();
    if (st != null && st['health']?['turns_running'] != 0) {
      throw Exception('Дождитесь завершения активных задач');
    }
    if (!mounted ||
        !await confirm(
          context,
          stop ? 'Остановить Rook?' : 'Запустить доступ с телефона?',
          stop
              ? 'Остановится общий процесс rookd для всех клиентов.'
              : '${st == null ? "" : "Общий rookd будет перезапущен. "}На $ip откроется TCP 9030 для зарегистрированных устройств. API останется локальным. Доступ сохранится после закрытия окна до остановки rookd.${internet ? networkDisclosure(relay.isEmpty ? 'public' : '@$relay') : ""}${fileDevice.isEmpty ? "" : "\nПриём файлов от $fileDevice в phone-inbox до остановки службы."}${chats == null ? "" : "\nЧаты проекта — $chats. Телефон увидит названия и последние ответы.${canStop ? ' Сможет останавливать активные чаты.' : ''}${canContinue ? ' Сможет продолжать завершённые чаты в режиме чтения.' : ''}${canApprove ? ' Получит аргументы запросов и сможет разрешать команды и изменения файлов от вашего имени.' : ''}"}',
          'Продолжить',
        )) {
      return;
    }
    if (st != null) {
      await runCli(['daemon', 'stop']);
      for (int i = 0; i < 30 && await status() != null; i++) {
        await Future.delayed(const Duration(milliseconds: 200));
      }
      if (await status() != null) throw Exception('Служба ещё работает');
    }
    listening = null;
    peer = null;
    sharedRoute = null;
    if (stop) return;
    await runCli(['devices', 'identity', '--init']);
    final addr = ip!;
    final current = started = options();
    final proc = await Process.start(
      bin('rook-bridge'),
      started,
      mode: ProcessStartMode.detachedWithStdio,
    );
    final ready = Completer<void>();
    var bound = false, msg = '';
    lines(proc.stderr).listen((s) => msg = s);
    lines(proc.stdout).listen(
      (line) {
        if (!identical(current, started)) return;
        if (line.startsWith('rook network: ')) peer = line.substring(14).trim();
        if (line == 'rook controller: $addr:9030') bound = true;
        if (line.startsWith('rook API:') && !ready.isCompleted) {
          ready.complete();
        }
      },
      onDone: () {
        if (!ready.isCompleted) {
          ready.completeError(Exception('Не удалось запустить rookd. $msg'));
        }
        if (identical(current, started) && listening == addr) listening = null;
      },
    );
    await ready.future.timeout(const Duration(seconds: 20));
    if (!bound || await status() == null) {
      throw Exception('Проверьте порт 9030. $msg');
    }
    if (internet && (!validPeer(peer) || (relayOf(peer) ?? '') != relay)) {
      throw Exception(
        'Параметры моста отличаются от выбранных. Проверьте версию rook-bridge.',
      );
    }
    listening = addr;
    sharedRoute = selection;
    if (startup) await autorun(true);
    if (mounted) {
      notice(
        context,
        peer == null
            ? 'Доступ в локальной сети включён'
            : 'Сетевой мост запущен. Проверьте соединение с телефона.',
      );
    }
  }

  Future<void> pair() async {
    final p = await Process.start(bin('rook_link'), [
      'pair',
      '$ip:9031',
      route!,
    ]);
    final err = lines(p.stderr).join('\n');
    final it = StreamIterator(lines(p.stdout));
    Future<Json> read() async {
      if (!await it.moveNext()) throw Exception(await err);
      return jsonDecode(it.current);
    }

    try {
      final data = await read();
      final code = jsonEncode({
        'v': relayOf(peer) == null ? 1 : 2,
        'name': Platform.localHostname,
        'host': ip,
        'port': 9030,
        'pairPort': 9031,
        'invite': data['invite'],
        if (peer != null) 'peer': peer,
      });
      if (!mounted) return;
      final next = read();
      var allowTasks = false;
      final pin = await showDialog<String>(
        context: context,
        builder: (c) => FutureBuilder<Json>(
          future: next,
          builder: (c, s) {
            if (s.hasError) {
              return AlertDialog(
                title: const Text('Сопряжение остановлено'),
                content: Text(issue(s.error!)),
                actions: [
                  TextButton(
                    onPressed: () => Navigator.pop(c),
                    child: const Text('Закрыть'),
                  ),
                ],
              );
            }
            final finger = s.data?['fingerprint'];
            return AlertDialog(
              title: Text(
                finger == null ? 'Подключить Android' : 'Проверка телефона',
              ),
              content: SingleChildScrollView(
                child: SizedBox(
                  width: 380,
                  child: Column(
                    children: [
                      if (finger == null) ...[
                        QrImageView(
                          data: code,
                          size: 300,
                          backgroundColor: Colors.white,
                        ),
                        const SizedBox(height: 12),
                        const Text(
                          'Откройте Rook на Android и отсканируйте код в течение 5 минут. Не пересылайте его.',
                        ),
                        ExpansionTile(
                          title: const Text('Ввести вручную'),
                          children: [SelectableText(code)],
                        ),
                      ] else ...[
                        const Text(
                          'Сверьте отпечаток целиком с экраном телефона. Для регистрации введите последние 8 символов и нажмите Enter.',
                        ),
                        const SizedBox(height: 16),
                        SelectableText(
                          finger,
                          style: const TextStyle(
                            fontFamily: 'Consolas',
                            color: mint,
                          ),
                        ),
                        StatefulBuilder(
                          builder: (_, update) => SwitchListTile(
                            title: const Text('Разрешить задания'),
                            subtitle: Text(
                              'Маршрут $route · отправка, просмотр результатов и отмена своих заданий. Чаты настраиваются отдельно.',
                            ),
                            value: allowTasks,
                            onChanged: (v) => update(() => allowTasks = v),
                          ),
                        ),
                        TextField(
                          autofocus: true,
                          maxLength: 8,
                          onSubmitted: (v) {
                            if (v.toLowerCase() == finger.substring(56)) {
                              Navigator.pop(c, v.toLowerCase());
                            }
                          },
                        ),
                      ],
                    ],
                  ),
                ),
              ),
              actions: [
                TextButton(
                  onPressed: () => Navigator.pop(c),
                  child: const Text('Отмена'),
                ),
              ],
            );
          },
        ),
      );
      if (pin == null) return;
      p.stdin.writeln('$pin ${allowTasks ? "on" : "off"}');
      await p.stdin.flush();
      final result = await read();
      if (mounted) {
        notice(
          context,
          result['confirmed'] == true
              ? 'Телефон получил идентификатор регистрации'
              : 'Регистрация создана. Проверьте, появился ли ПК на телефоне. Старая версия не подтверждает получение.',
        );
      }
    } finally {
      p.kill();
      await it.cancel();
      await load();
    }
  }

  @override
  Widget build(BuildContext context) => Scaffold(
    appBar: AppBar(
      title: const Text('Телефоны'),
      actions: [
        IconButton(
          onPressed: busy ? null : () => guard(load),
          icon: const Icon(Icons.refresh),
        ),
      ],
    ),
    body: Center(
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 720),
        child: ListView(
          padding: const EdgeInsets.all(24),
          children: [
            const Text(
              'Прямое подключение',
              style: TextStyle(fontSize: 26, fontWeight: FontWeight.bold),
            ),
            const SizedBox(height: 8),
            const Text(
              'Подключите телефон к той же сети Wi-Fi. Для соединения нужны TCP 9030 и временный порт 9031. Доступ к терминалу и настройкам модели остаётся на компьютере.',
              style: TextStyle(color: dim),
            ),
            const SizedBox(height: 20),
            if (busy) const LinearProgressIndicator(),
            if (error.isNotEmpty)
              SelectableText(
                error,
                style: const TextStyle(color: Colors.orangeAccent),
              ),
            if (loaded && routes.isEmpty)
              FilledButton(
                onPressed: busy ? null : () => guard(setup),
                child: const Text('Создать маршрут для текущего проекта'),
              ),
            if (routes.isNotEmpty) ...[
              for (final r in routes)
                ListTile(
                  leading: Icon(
                    route == r['route']
                        ? Icons.radio_button_checked
                        : Icons.radio_button_off,
                    color: mint,
                  ),
                  onTap: busy
                      ? null
                      : () => setState(() {
                          route = r['route'];
                          device = fileDevice = '';
                          canStop = canContinue = canApprove = false;
                        }),
                  title: Text("${r['route']}  ·  ${r['workspace']}"),
                  subtitle: Text(
                    "${r['task']}\nАвтономный режим ${r['autonomous'] == true ? 'включён' : 'отключён'}",
                  ),
                ),
              const SizedBox(height: 16),
              if (ips.isEmpty)
                const Text('Нет подключения к сети')
              else
                DropdownButton<String>(
                  value: ip,
                  items: [
                    for (final v in ips)
                      DropdownMenuItem(value: v, child: Text('$v   ·   IPv4')),
                  ],
                  onChanged: busy ? null : (v) => setState(() => ip = v),
                ),
              SwitchListTile(
                title: const Text('Подключение через интернет'),
                subtitle: Text(
                  relay.isEmpty
                      ? 'Mainline DHT, прямой UDP и резервный ретранслятор n0'
                      : '$relay · без Mainline и n0',
                ),
                value: internet,
                onChanged: busy ? null : (v) => setState(() => internet = v),
              ),
              if (internet)
                Wrap(
                  children: [
                    TextButton(
                      onPressed: busy ? null : () => guard(pickRelay),
                      child: Text(
                        relay.isEmpty
                            ? 'Свой ретранслятор'
                            : 'Изменить ретранслятор',
                      ),
                    ),
                    if (relay.isEmpty)
                      TextButton(
                        onPressed: busy ? null : () => guard(pickBootstrap),
                        child: Text(
                          bootstrap.isEmpty ? 'Узлы Mainline' : bootstrap,
                        ),
                      ),
                    if (relay.isEmpty)
                      TextButton(
                        onPressed: busy ? null : () => guard(checkUdp),
                        child: const Text('Проверить UDP через STUN'),
                      ),
                  ],
                ),
              DropdownButton<String>(
                isExpanded: true,
                value: device,
                items: [
                  const DropdownMenuItem(
                    value: '',
                    child: Text('Не открывать чаты'),
                  ),
                  for (final d in candidates)
                    DropdownMenuItem<String>(
                      value: d['id'],
                      child: Text(
                        "Чаты · ${d['id']}",
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
                onChanged: busy
                    ? null
                    : (v) => setState(() {
                        device = v ?? '';
                        canStop = canContinue = canApprove = false;
                      }),
              ),
              if (device.isNotEmpty) ...[
                SwitchListTile(
                  title: const Text('Разрешить остановку активных чатов'),
                  subtitle: const Text(
                    'Изменения вступят в силу при запуске доступа.',
                  ),
                  value: canStop,
                  onChanged: busy ? null : (v) => setState(() => canStop = v),
                ),
                SwitchListTile(
                  title: const Text('Разрешить продолжение чатов'),
                  subtitle: const Text(
                    'Режим чтения без внешних инструментов. Провайдер модели может получить историю чата и содержимое файлов проекта. '
                    'В rookd 0.28 после сообщения с телефона команда /continue на ПК сохраняет режим чтения. Новый запрос с ПК начинает контекст заново.',
                  ),
                  value: canContinue,
                  onChanged: busy
                      ? null
                      : (v) => setState(() => canContinue = v),
                ),
                SwitchListTile(
                  title: const Text('Подтверждать действия с телефона'),
                  subtitle: const Text(
                    'Для активных чатов проекта. Разрешает просмотр аргументов и разовое подтверждение команд или изменений файлов. Только до остановки службы.',
                  ),
                  value: canApprove,
                  onChanged: busy
                      ? null
                      : (v) => setState(() => canApprove = v),
                ),
              ],
              const Text('Принимать файлы с телефона'),
              DropdownButton<String>(
                isExpanded: true,
                value: fileDevice,
                onChanged: busy
                    ? null
                    : (v) => setState(() => fileDevice = v ?? ''),
                items: [
                  const DropdownMenuItem(
                    value: '',
                    child: Text('Не принимать файлы'),
                  ),
                  for (final d in candidates)
                    DropdownMenuItem<String>(
                      value: d['id'],
                      child: Text(
                        "Файлы · ${d['id']}",
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
              ),
              const Text(
                'Отдельное право до остановки службы. До 8 файлов по 8 МиБ вне проекта. Автозапуск не включает приём.',
              ),
              if (inbox.isNotEmpty)
                ListTile(
                  leading: const Icon(Icons.folder_outlined),
                  title: const Text('Файлы с телефона'),
                  subtitle: SelectableText(inbox),
                  trailing: IconButton(
                    tooltip: 'Открыть папку приёма',
                    icon: const Icon(Icons.folder_open),
                    onPressed: () async {
                      try {
                        if (await FileSystemEntity.type(
                              inbox,
                              followLinks: false,
                            ) !=
                            FileSystemEntityType.directory) {
                          throw Exception(
                            'Папка появится после начала передачи.',
                          );
                        }
                        await Process.start(
                          path.join(
                            Platform.environment['SystemRoot']!,
                            'explorer.exe',
                          ),
                          [inbox],
                        );
                      } catch (e) {
                        if (context.mounted) notice(context, issue(e));
                      }
                    },
                  ),
                ),
              if (listening != null)
                Text(
                  'Запущено · $listening · ${peer == null ? "Локально" : (relayOf(peer) ?? "Публичная сеть")}${sharedRoute == null ? "" : " · $sharedRoute"}',
                  style: const TextStyle(color: mint),
                ),
              SwitchListTile(
                title: const Text('Автозапуск при входе в Windows'),
                subtitle: const Text(
                  'При входе сохраняются права на задания для каждого телефона. Чаты остаются закрыты. Остановка службы не отключает автозапуск.',
                ),
                value: startup,
                onChanged:
                    busy ||
                        !startup &&
                            (listening != ip ||
                                ip == null ||
                                internet != (peer != null) ||
                                internet && (relayOf(peer) ?? "") != relay ||
                                (selection) != sharedRoute)
                    ? null
                    : (v) => guard(() => autorun(v)),
              ),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  FilledButton(
                    onPressed: busy || ip == null
                        ? null
                        : () => guard(() => service()),
                    child: const Text('Запустить доступ'),
                  ),
                  OutlinedButton(
                    onPressed: busy || ip == null || ip != listening
                        ? null
                        : () => guard(pair),
                    child: const Text('Показать QR'),
                  ),
                  TextButton(
                    onPressed: busy
                        ? null
                        : () => guard(() => service(stop: true)),
                    child: const Text('Остановить rookd'),
                  ),
                ],
              ),
            ],
            const Divider(height: 44),
            const Text(
              'Зарегистрированные устройства',
              style: TextStyle(fontSize: 18),
            ),
            Align(
              alignment: Alignment.centerLeft,
              child: TextButton.icon(
                onPressed: busy ? null : () => guard(activity),
                icon: const Icon(Icons.history),
                label: const Text('Журнал устройств'),
              ),
            ),
            Align(
              alignment: Alignment.centerLeft,
              child: TextButton.icon(
                icon: const Icon(Icons.sync_lock),
                label: const Text('Синхронизация отзывов между ПК'),
                onPressed: busy
                    ? null
                    : () => guard(() async {
                        await showDialog<void>(
                          context: context,
                          builder: (_) => Revokers(
                            (args) async =>
                                jsonDecode(
                                      await runCli([
                                        '--json',
                                        'devices',
                                        ...args,
                                      ]),
                                    )
                                    as Json,
                            localPeer: listening == null ? null : peer,
                          ),
                        );
                        if (mounted) await load();
                      }),
              ),
            ),
            if (devices.isEmpty)
              const Text('Пока нет устройств', style: TextStyle(color: dim)),
            for (final d in devices) ...[
              ListTile(
                title: Text("${d['route']} · ${d['id']}"),
                subtitle: SelectableText(d['phone'].toString()),
                trailing: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    IconButton(
                      tooltip: 'Задания этой регистрации',
                      icon: const Icon(Icons.checklist),
                      onPressed: busy ? null : () => jobs(d['id']),
                    ),
                    TextButton(
                      onPressed: busy
                          ? null
                          : () => guard(() async {
                              if (await confirm(
                                context,
                                'Отозвать доступ?',
                                "${d['id']}\nНовые команды и запуск из очереди будут запрещены. Уже запущенные задания продолжат работу. После отзыва можно выбрать задания для отмены.",
                                'Отозвать',
                              )) {
                                await runCli(['devices', 'revoke', d['id']]);
                                if (mounted) await jobs(d['id']);
                                if (mounted) await load();
                              }
                            }),
                      child: const Text('Отозвать'),
                    ),
                  ],
                ),
              ),
              SwitchListTile(
                title: const Text('Задания этого телефона'),
                subtitle: Text(
                  'Маршрут ${d["route"]} · чаты настраиваются отдельно',
                ),
                value: d['tasks'] == true,
                onChanged: busy || d['tasks'] is! bool
                    ? null
                    : (enabled) => guard(() async {
                        if (!await confirm(
                          context,
                          enabled ? 'Разрешить задания?' : 'Отключить задания?',
                          "${d['route']} · ${d['id']}\n${enabled ? 'Телефон сможет отправлять задания, просматривать их состояние и результаты, отменять свои задания.' : 'Телефон потеряет доступ к заданиям. Уже запущенные задачи проверьте и при необходимости остановите на ПК.'}",
                          enabled ? 'Разрешить' : 'Отключить',
                        )) {
                          return;
                        }
                        await runCli([
                          'devices',
                          'tasks',
                          d['id'],
                          enabled ? 'on' : 'off',
                        ]);
                        await load();
                      }),
              ),
            ],
          ],
        ),
      ),
    ),
  );
}
