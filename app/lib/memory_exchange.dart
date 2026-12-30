import 'dart:async';
import 'dart:typed_data';
import 'memory_peers.dart';
import 'dart:convert';
import 'dart:io';
import 'package:flutter/material.dart';
import 'common.dart';
import 'host.dart' show bin;
import 'memory_space.dart';

class _Disconnected extends FormatException {
  const _Disconnected()
    : super(
        'Передача прервана. Проверьте сеть, ID обоих устройств и имя пространства.',
      );
}

enum DuplexRole { host, join }

class MemoryTransfer {
  MemoryTransfer(this.space, {String? executable, this.environment})
    : executable = executable ?? bin('rook-bridge') {
    if (space.mode != 'peer') {
      throw const FormatException('Обмен доступен только в режиме peer.');
    }
  }
  final MemorySpace space;
  final String executable;
  final Map<String, String>? environment;
  Process? _process;
  bool _closed = false;
  String _key(String network) => spaceDigest([
    space.id,
    space.directory,
    network.startsWith('--lan=') ? 'lan' : network,
  ]);
  Future<String> identity(String network) async {
    final result = await Process.run(executable, [
      'memory-id',
      _key(network),
    ], environment: environment);
    final id = result.stdout.toString().trim();
    if (result.exitCode != 0 || !RegExp(r'^[a-f0-9]{64}$').hasMatch(id)) {
      throw const FormatException(
        'Ключ пространства недоступен. Обновите rook-bridge.',
      );
    }
    return id;
  }

  Completer<void>? _stop;
  void stopSync() {
    final stop = _stop;
    if (stop != null && !stop.isCompleted) {
      stop.complete();
      _process?.kill();
    }
  }

  void close() {
    _closed = true;
    stopSync();
    _process?.kill();
  }

  MemoryPeers peers(String local) =>
      MemoryPeers(local, environment: environment);

  // The role is fixed for the lifetime of the consent. Only transport
  // interruptions retry. Trust, scope, snapshot and storage errors stop it.
  Future<void> synchronize(
    MemoryGrant grant,
    String network, {
    ProjectMemory? publish,
    DuplexRole? duplex,
    required Future<void> Function() validate,
    required void Function(String) report,
    Duration duration = const Duration(minutes: 15),
    Duration interval = const Duration(seconds: 30),
    void Function()? listening,
    void Function(ReplicaUpdate)? received,
  }) async {
    if (_closed ||
        _stop != null ||
        (duplex != null && publish == null) ||
        _process != null ||
        duration > const Duration(minutes: 15) ||
        duration <= Duration.zero ||
        interval <= Duration.zero) {
      throw const FormatException('Сеанс обмена недоступен.');
    }
    final stop = _stop = Completer<void>();
    final clock = Stopwatch()..start();
    final expiry = Timer(duration, stopSync);
    bool active() => !stop.isCompleted && !_closed && clock.elapsed < duration;
    Future<void> check() async {
      await validate();
      if (!active()) throw revoked;
    }

    final listener = duplex == null
        ? publish != null
        : duplex == DuplexRole.host;
    var count = 0;
    try {
      while (active()) {
        try {
          report(listener ? 'Ожидаю подключения…' : 'Подключаюсь…');
          final raw = await exchange(
            grant,
            network,
            validate: check,
            duplex: duplex,
            current: publish == null ? null : () => space.snapshot(publish),
            ready: listening,
          );
          if (!active()) break;
          if (publish == null || duplex != null) {
            final update = await space.review(grant.peer, raw, automatic: true);
            await grant.whileCurrent(() async {
              await check();
              await update.apply();
            });
            received?.call(update);
            report(
              'Принято снимков: ${++count}. Добавлено: ${update.added.length}, удалено: ${update.removed.length}.',
            );
          } else {
            report('Передано снимков: ${++count}.');
          }
        } on _Disconnected {
          if (!active()) break;
          await grant.check();
          report('Нет связи. Повторю подключение.');
        }
        if (active()) {
          // Re-open the listener before the receiver's next poll.
          final pause = listener && count > 0 ? interval ~/ 2 : interval;
          final tick = Completer<void>();
          final timer = Timer(pause, tick.complete);
          try {
            await Future.any([stop.future, tick.future]);
          } finally {
            timer.cancel();
          }
        }
      }
    } catch (_) {
      if (active()) rethrow;
    } finally {
      expiry.cancel();
      _stop = null;
    }
  }

  // The bridge checks this separate scope before requesting any bytes.
  // Never send names, the raw target ID or an entire trust list.
  String _notice(String sender, String receiver, String target) =>
      spaceDigest(['rook-withdrawal-v1', space.id, sender, receiver, target]);

  Future<void> sendWithdrawal(
    MemoryGrant recipient,
    String network,
    MemoryWithdrawal target, {
    void Function()? ready,
    Future<void> Function()? validate,
  }) async {
    await _exchange(
      recipient,
      network,
      notice: true,
      withdrawal: target,
      snapshot: _notice(recipient.local, recipient.peer, target.peer),
      ready: ready,
      validate: validate,
    );
  }

  Future<MemoryGrant?> receiveWithdrawal(
    MemoryGrant source,
    String network, {
    Future<void> Function()? validate,
  }) async {
    final contacts = await peers(source.local).list();
    final digest = await _exchange(
      source,
      network,
      notice: true,
      validate: validate,
    );
    if (!RegExp(r'^[a-f0-9]{64}$').hasMatch(digest)) {
      throw const FormatException('Некорректное уведомление.');
    }
    for (final grant in contacts) {
      if (grant.peer != source.peer &&
          _notice(source.peer, source.local, grant.peer) == digest) {
        await grant.check();
        return grant;
      }
    }
    return null;
  }

  Future<String> exchange(
    MemoryGrant grant,
    String network, {
    String? snapshot,
    DuplexRole? duplex,
    Future<String> Function()? current,
    void Function()? ready,
    Future<void> Function()? validate,
  }) => _exchange(
    grant,
    network,
    snapshot: snapshot,
    duplex: duplex,
    current: current,
    ready: ready,
    validate: validate,
  );

  Future<String> _exchange(
    MemoryGrant grant,
    String network, {
    bool notice = false,
    MemoryWithdrawal? withdrawal,
    String? snapshot,
    DuplexRole? duplex,
    Future<String> Function()? current,
    void Function()? ready,
    Future<void> Function()? validate,
  }) async {
    if (_closed ||
        _process != null ||
        grant.local != await identity(network) ||
        !grant.belongsTo(peers(grant.local))) {
      throw revoked;
    }
    await grant.check();
    await validate?.call();
    if (_closed || _process != null) throw revoked;
    final sending = snapshot != null || current != null;
    if (duplex != null && current == null) {
      throw const FormatException('Нет источника обмена.');
    }
    final operation = switch (duplex) {
      DuplexRole.host => 'memory-host',
      DuplexRole.join => 'memory-join',
      null => sending ? 'memory-offer' : 'memory-pull',
    };
    final proc = await Process.start(executable, [
      operation,
      _key(network),
      notice
          ? spaceDigest(['rook-withdrawal-v1', space.id])
          : spaceDigest(space.id),
      grant.peer,
      network,
    ], environment: environment);
    _process = proc;
    if (_closed || _stop?.isCompleted == true) proc.kill();
    var finished = false, invalid = false, checking = false;
    final timer = Timer(const Duration(seconds: 135), () => proc.kill());
    final watcher = Timer.periodic(const Duration(seconds: 1), (_) async {
      if (checking || finished) return;
      checking = true;
      try {
        await grant.check();
      } catch (_) {
        if (!finished) {
          invalid = true;
          proc.kill();
        }
      } finally {
        checking = false;
      }
    });
    try {
      Future<String> communicate() async {
        if (!sending) {
          await proc.stdin.close();
          return utf8.decoder.bind(proc.stdout).join();
        }
        var pending = false, provided = false;
        String? incoming;
        await for (final line
            in proc.stdout
                .transform(utf8.decoder)
                .transform(const LineSplitter())) {
          if (line == 'READY' && !pending) {
            pending = true;
            ready?.call();
          } else if (line == 'REQUEST' && pending && !provided) {
            try {
              await validate?.call();
              final data = utf8.encode(
                current == null ? snapshot! : await current(),
              );
              if (current != null) await validate?.call();
              final length = ByteData(4)..setUint32(0, data.length);
              // Serialize the last authorization and local handoff with revocation.
              await grant.whileCurrent(() async {
                await withdrawal?.checkFor(grant);
                if (_closed || invalid || _stop?.isCompleted == true) {
                  throw revoked;
                }
                proc.stdin.add(length.buffer.asUint8List());
                proc.stdin.add(data);
                await proc.stdin.close();
              });
            } catch (_) {
              // EOF lets the authenticated receiver see a QUIC close promptly.
              invalid = true;
              await proc.stdin.close();
              await proc.exitCode.timeout(
                const Duration(seconds: 3),
                onTimeout: () => -1,
              );
              rethrow;
            }
            provided = true;
          } else if (duplex != null &&
              provided &&
              incoming == null &&
              line.startsWith('DATA ')) {
            incoming = line.substring(5);
          } else {
            throw const FormatException('Обновите rook-bridge.');
          }
        }
        if (!provided) {
          throw invalid ? revoked : const _Disconnected();
        }
        if (duplex != null && incoming == null) throw const _Disconnected();
        return incoming ?? '';
      }

      final results = await Future.wait<dynamic>([
        communicate(),
        proc.stderr.drain<void>(),
        proc.exitCode,
      ], eagerError: true);
      finished = true;
      await grant.check();
      if (results.last != 0 || _closed) {
        throw const _Disconnected();
      }
      return results.first as String;
    } finally {
      timer.cancel();
      watcher.cancel();
      _process = null;
      if (!finished) proc.kill();
    }
  }
}

class MemoryExchange extends StatefulWidget {
  const MemoryExchange(this.space, this.project, {super.key});
  final MemorySpace space;
  final ProjectMemory project;
  @override
  State<MemoryExchange> createState() => _MemoryExchangeState();
}

class _MemoryExchangeState extends State<MemoryExchange> {
  late final transfer = MemoryTransfer(widget.space);
  final peer = TextEditingController(), address = TextEditingController();
  String network = 'lan', status = '', id = '';
  bool busy = false, auto = false, both = false, changed = false;
  int generation = 0;
  bool get ownRelay => network == 'relay' || network == 'relay-only';
  String get option => switch (network) {
    'lan' => '--lan=${address.text.trim()}',
    'relay' => '--relay=${address.text.trim()}',
    'relay-only' => '--relay-only=${address.text.trim()}',
    'internet' => '--internet',
    _ => throw const FormatException('Неизвестный режим сети.'),
  };
  @override
  void initState() {
    super.initState();
    identify();
  }

  @override
  void dispose() {
    transfer.close();
    peer.dispose();
    address.dispose();
    super.dispose();
  }

  Future<void> identify() async {
    final request = ++generation;
    setState(() {
      id = '';
      known = [];
      selected = null;
      status = '';
    });
    if (ownRelay && !address.text.trim().startsWith('https://')) {
      return;
    }
    try {
      final value = await transfer.identity(option);
      final list = await transfer.peers(value).list();
      if (mounted && request == generation) {
        setState(() {
          id = value;
          known = list;
        });
      }
    } catch (e) {
      if (mounted && request == generation) setState(() => status = issue(e));
    }
  }

  Future<bool> review(
    String title,
    String message,
    List<Json> add,
    List<Json> remove,
    String action,
  ) async {
    final changes = [...add, ...remove];
    return await showDialog<bool>(
          context: context,
          builder: (c) => AlertDialog(
            title: Text(title),
            content: SizedBox(
              width: 560,
              height: 380,
              child: Column(
                children: [
                  Text(message),
                  Text('Добавлено ${add.length} · убрано ${remove.length}'),
                  Expanded(
                    child: ListView.builder(
                      itemCount: changes.length,
                      itemBuilder: (_, i) => ListTile(
                        leading: Icon(
                          i < add.length ? Icons.add : Icons.remove,
                        ),
                        title: SelectableText(changes[i]['text']),
                        subtitle: Text(
                          (changes[i]['tags'] as List).join(' · '),
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
            actions: [
              TextButton(
                onPressed: () => Navigator.pop(c, false),
                child: const Text('Отмена'),
              ),
              FilledButton(
                onPressed: () => Navigator.pop(c, true),
                child: Text(action),
              ),
            ],
          ),
        ) ??
        false;
  }

  List<MemoryGrant> known = [];
  MemoryGrant? selected;
  Future<void> pair() async {
    final other = peer.text.trim().toLowerCase();
    if (!RegExp(r'^[a-f0-9]{64}$').hasMatch(other) || other == id) {
      setState(() => status = 'Введите полный ID второго устройства.');
      return;
    }
    final local = id;
    final name = await ask(
      context,
      'Доверять этому устройству?',
      'Имя устройства',
      info:
          'Пространство ${widget.space.id}\nМой ID $local\nВторой ID $other\nСверьте оба ID по доверенному каналу. Каждый снимок потребует подтверждения.',
      button: 'Добавить',
    );
    if (!mounted || name == null || local != id) return;
    try {
      final store = transfer.peers(local);
      final grant = await store.trust(other, name);
      final list = await store.list();
      if (mounted && id == local) {
        setState(() {
          known = list;
          selected = list.singleWhere((g) => g.peer == grant.peer);
          peer.clear();
          status = '';
        });
      }
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    }
  }

  Future<void> revoke() async {
    final grant = selected;
    if (grant == null) return;
    final retain = await showDialog<bool>(
      context: context,
      builder: (c) => AlertDialog(
        title: const Text('Отозвать доверие?'),
        scrollable: true,
        content: Text(
          '${grant.name}\n${grant.peer}\nНовые передачи по этому ID будут запрещены. Сохранённые копии останутся на устройствах. Чтобы затем уведомить другие ПК вручную, сохраните запись об отзыве с именем и ID в локальном профиле.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(c),
            child: const Text('Отмена'),
          ),
          TextButton(
            onPressed: () => Navigator.pop(c, true),
            child: const Text('Отозвать и сохранить запись'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(c, false),
            child: const Text('Только отозвать'),
          ),
        ],
      ),
    );
    if (!mounted || retain == null) return;
    try {
      await grant.revoke(retainNotice: retain);
      if (mounted) {
        setState(() {
          known.removeWhere((g) => g.peer == grant.peer);
          selected = null;
          status = 'Доверие отозвано.';
        });
      }
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    }
  }

  Future<void> notices() async {
    final local = id;
    try {
      final rows = await transfer.peers(local).withdrawals();
      if (!mounted || id != local || busy) return;
      if (rows.isEmpty) {
        setState(
          () => status =
              'Нет записей. При отзыве выберите «Отозвать и сохранить запись».',
        );
        return;
      }
      final choice = await showDialog<(MemoryWithdrawal, bool)>(
        context: context,
        builder: (c) => SimpleDialog(
          title: const Text('Сохранённые отзывы'),
          children: [
            for (final row in rows)
              ListTile(
                title: Text(row.name),
                subtitle: Text(row.peer),
                trailing: IconButton(
                  tooltip: 'Удалить запись без восстановления доверия',
                  icon: const Icon(Icons.delete_outline),
                  onPressed: () => Navigator.pop(c, (row, false)),
                ),
                onTap: selected == null
                    ? null
                    : () => Navigator.pop(c, (row, true)),
              ),
            const Padding(
              padding: EdgeInsets.all(16),
              child: Text(
                'Для отправки выберите доверенное устройство в окне обмена, затем нажмите на запись здесь.',
              ),
            ),
          ],
        ),
      );
      if (!mounted || choice == null || id != local) return;
      if (choice.$2) {
        await start(true, noticeOnly: true, withdrawal: choice.$1);
      } else if (await confirm(
        context,
        'Удалить запись об отзыве?',
        '${choice.$1.name}\nДоверие не восстановится. Повторно отправить это уведомление будет нельзя.',
        'Удалить',
      )) {
        await choice.$1.forget();
        if (mounted) setState(() => status = 'Запись удалена.');
      }
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    }
  }

  Future<void> notifyPeer(
    MemoryGrant grant,
    String route,
    MemoryWithdrawal? target,
  ) async {
    if (target != null) {
      if (!await confirm(
            context,
            'Сообщить об отзыве?',
            'Получатель — ${grant.name}\n${grant.peer}\n\nОтозвано — ${target.name}\n${target.peer}\n\nПолучатель сможет проверить совпадение ID. Имена и память проекта не передаются.',
            'Отправить',
          ) ||
          !mounted) {
        return;
      }
      setState(() => status = 'Ожидаю приёма уведомления…');
      await transfer.sendWithdrawal(
        grant,
        route,
        target,
        validate: validateBinding,
      );
      if (mounted) {
        setState(
          () => status =
              'Уведомление передано. Решение принимает владелец второго ПК.',
        );
      }
      return;
    }
    setState(() => status = 'Получаю уведомление…');
    final match = await transfer.receiveWithdrawal(
      grant,
      route,
      validate: validateBinding,
    );
    if (!mounted) return;
    if (match == null) {
      setState(() => status = 'Среди доверенных устройств совпадений нет.');
      return;
    }
    setState(() => status = 'Права не изменены.');
    if (!await confirm(
          context,
          'Отозвать доверие на этом ПК?',
          'Источник сообщения — ${grant.name}\n${grant.peer}\n\nСообщает об отзыве устройства ${match.name}\n${match.peer}\n\nПроверьте информацию по независимому каналу. Сохранённые копии останутся на диске.',
          'Отозвать на этом ПК',
        ) ||
        !mounted) {
      return;
    }
    await validateBinding();
    if (!mounted) return;
    await match.revoke(reportedBy: grant);
    if (mounted) {
      setState(() {
        known.removeWhere((g) => g.peer == match.peer);
        status = 'Доверие к ${match.name} отозвано на этом ПК.';
      });
    }
  }

  Future<void> validateBinding() async {
    final current = await MemorySpace.configured(widget.project.workspace);
    if (current?.mode != 'peer' ||
        current?.directory != widget.space.directory) {
      throw const FormatException('Привязка изменилась. Обновите память.');
    }
  }

  Future<void> start(
    bool send, {
    bool noticeOnly = false,
    MemoryWithdrawal? withdrawal,
  }) async {
    final grant = selected;
    if (grant == null || grant.local != id) return;
    final other = grant.peer;
    final route = option;
    setState(() {
      busy = true;
      status = '';
    });
    try {
      if (!RegExp(r'^[0-9a-f]{64}$').hasMatch(other) || other == id) {
        throw const FormatException('Нужен полный ID другого устройства.');
      }
      if (network == 'lan' &&
          !RegExp(
            r'^\d{1,3}(\.\d{1,3}){3}:\d{1,5}$',
          ).hasMatch(address.text.trim())) {
        throw const FormatException('Введите IPv4 и порт отправителя.');
      }
      await grant.check();
      await validateBinding();
      if (await transfer.identity(route) != id) {
        throw const FormatException('ID изменился. Откройте обмен заново.');
      }
      if (!mounted) return;
      if (noticeOnly) {
        await notifyPeer(grant, route, withdrawal);
        return;
      }
      if (auto) {
        final allowed = await confirm(
          context,
          both
              ? 'Двусторонний обмен на 15 минут?'
              : send
              ? 'Включить автопередачу на 15 минут?'
              : 'Включить автоприём на 15 минут?',
          '${grant.name} · ${widget.space.id}\n$other\n\n${both
              ? "Оба ПК будут передавать текущие и новые факты проекта и собственные заметки пространства. Входящие снимки заменят копию второго ПК, включая удаления, без просмотра каждого изменения. Собственные записи сохранятся."
              : send
              ? "Этот ПК сможет получать все текущие и новые факты проекта и собственные заметки пространства без просмотра каждого снимка."
              : "Снимки от этого ПК будут заменять его копию без просмотра, включая удаления. Ваши заметки сохранятся."}\n\nЗакрытие окна остановит обмен.',
          'Включить',
        );
        if (!allowed || !mounted) return;
        await transfer.synchronize(
          grant,
          route,
          publish: send || both ? widget.project : null,
          duplex: both ? (send ? DuplexRole.host : DuplexRole.join) : null,
          validate: validateBinding,
          received: (_) => changed = true,
          report: (message) {
            if (mounted) setState(() => status = message);
          },
        );
        if (mounted) setState(() => status = 'Автообмен завершён.');
        return;
      }
      if (send) {
        final raw = await widget.space.snapshot(widget.project);
        if (!mounted ||
            !await review(
              'Передать снимок ${widget.space.id}?',
              'Получатель $other\nПроверьте записи. Уже переданные данные нельзя отозвать.',
              (jsonDecode(raw)['facts'] as List).cast<Json>(),
              [],
              'Передать',
            ) ||
            !mounted) {
          return;
        }
        final binding = await MemorySpace.configured(widget.project.workspace);
        if (binding?.mode != 'peer' ||
            binding?.directory != widget.space.directory ||
            await transfer.identity(route) != id) {
          throw const FormatException(
            'Привязка или ID изменились. Откройте обмен заново.',
          );
        }
        if (!mounted) return;
        setState(() => status = 'Запуск…');
        await transfer.exchange(
          grant,
          route,
          validate: validateBinding,
          snapshot: raw,
          ready: () {
            if (mounted) {
              setState(() => status = 'Ожидаю получателя до двух минут…');
            }
          },
        );
        if (mounted) {
          setState(
            () => status =
                'Снимок доставлен. Сохранение на другом ПК не проверено.',
          );
        }
      } else {
        setState(() => status = 'Получение снимка…');
        final raw = await transfer.exchange(
          grant,
          route,
          validate: validateBinding,
        );
        final update = await widget.space.review(other, raw);
        if (!mounted) return;
        setState(() => status = 'Копия не изменена.');
        if (update.added.isEmpty && update.removed.isEmpty) {
          if (update.advanceOnly) {
            await validateBinding();
            if (mounted) await grant.whileCurrent(update.apply);
          }
          return;
        }
        if (!await review(
              'Обновить копию ${widget.space.id}?',
              'Источник $other\nИзменится только копия этого устройства.',
              update.added,
              update.removed,
              'Сохранить копию',
            ) ||
            !mounted) {
          return;
        }
        final binding = await MemorySpace.configured(widget.project.workspace);
        if (binding?.directory != widget.space.directory ||
            binding?.mode != 'peer') {
          throw const FormatException('Привязка изменилась.');
        }
        if (!mounted) return;
        await grant.whileCurrent(update.apply);
        if (mounted) Navigator.pop(context, true);
      }
    } catch (e) {
      if (mounted) setState(() => status = issue(e));
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text('Обмен · ${widget.space.id}'),
    scrollable: true,
    content: SizedBox(
      width: 560,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          DropdownButton<String>(
            isExpanded: true,
            value: network,
            items: const [
              DropdownMenuItem(value: 'lan', child: Text('Напрямую по IP')),
              DropdownMenuItem(
                value: 'internet',
                child: Text('Интернет · публичный поиск и реле'),
              ),
              DropdownMenuItem(value: 'relay', child: Text('Своё реле')),
              DropdownMenuItem(
                value: 'relay-only',
                child: Text('Только своё реле'),
              ),
            ],
            onChanged: busy
                ? null
                : (v) {
                    network = v!;
                    address.clear();
                    peer.clear();
                    identify();
                  },
          ),
          if (network != 'internet')
            TextField(
              enabled: !busy,
              controller: address,
              decoration: InputDecoration(
                labelText: network == 'lan'
                    ? 'IPv4:порт отправителя'
                    : 'https://relay.example.org',
              ),
              onChanged: (_) {
                if (ownRelay) {
                  ++generation;
                  peer.clear();
                  setState(() {
                    id = '';
                    known = [];
                    selected = null;
                  });
                }
              },
              onSubmitted: (_) => identify(),
            ),
          if (ownRelay)
            TextButton(
              onPressed: busy ? null : identify,
              child: const Text('Применить адрес'),
            ),
          if (network == 'relay-only')
            const Text(
              'Прямые соединения и публичный поиск отключены. На втором ПК выберите тот же режим и адрес реле. Сверьте новые ID.',
            ),
          if (network == 'internet')
            const Text(
              'Поиск и реле могут видеть сетевые адреса и ID. Отправитель публикует адрес устройства.',
            ),
          const SizedBox(height: 10),
          const Text('Мой ID для этого пространства и сети'),
          SelectableText(id, style: const TextStyle(color: mint)),
          if (known.isNotEmpty)
            Row(
              children: [
                Expanded(
                  child: DropdownButton<MemoryGrant>(
                    isExpanded: true,
                    hint: const Text('Выберите доверенное устройство'),
                    value: selected,
                    onChanged: busy
                        ? null
                        : (v) => setState(() => selected = v),
                    items: known
                        .map(
                          (g) => DropdownMenuItem(
                            value: g,
                            child: Text(
                              '${g.name} · ${g.peer.substring(0, 12)}',
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                        )
                        .toList(),
                  ),
                ),
                TextButton(
                  onPressed: selected == null ? null : revoke,
                  child: const Text('Отозвать'),
                ),
              ],
            ),
          if (selected != null) SelectableText(selected!.peer),
          if (!busy && id.isNotEmpty)
            Wrap(
              children: [
                TextButton(
                  onPressed: notices,
                  child: const Text('Сохранённые отзывы'),
                ),
                TextButton(
                  onPressed: selected == null
                      ? null
                      : () => start(false, noticeOnly: true),
                  child: const Text('Получить сообщение об отзыве'),
                ),
              ],
            ),
          if (!busy)
            Row(
              children: [
                Expanded(
                  child: TextField(
                    controller: peer,
                    enabled: id.isNotEmpty,
                    decoration: const InputDecoration(
                      labelText: 'ID нового устройства',
                    ),
                  ),
                ),
                TextButton(
                  onPressed: id.isEmpty ? null : pair,
                  child: const Text('Добавить'),
                ),
              ],
            ),
          CheckboxListTile(
            contentPadding: EdgeInsets.zero,
            value: auto,
            onChanged: busy ? null : (v) => setState(() => auto = v == true),
            title: const Text('Автообмен на 15 минут'),
            subtitle: const Text(
              'Включите на обоих ПК и оставьте окно открытым.',
            ),
          ),
          if (auto)
            CheckboxListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('В обе стороны'),
              value: both,
              onChanged: busy ? null : (v) => setState(() => both = v == true),
            ),
          if (auto && both)
            const Text(
              'Сверьте ID и включите этот режим на обоих ПК. На первом нажмите «Ожидать», на втором «Подключиться». В локальной сети укажите адрес первого ПК.',
            )
          else if (auto)
            const Text(
              'Сверьте ID. На источнике нажмите «Автопередача», на втором ПК «Автоприём».',
            )
          else
            const Text(
              'Сверьте оба ID по доверенному каналу. Сначала нажмите «Передать» на отправителе, затем «Получить» на втором ПК.',
            ),
          if (status.isNotEmpty)
            Text(status, style: const TextStyle(color: Colors.orangeAccent)),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () {
          transfer.close();
          Navigator.pop(context, changed);
        },
        child: Text(busy ? 'Прервать' : 'Закрыть'),
      ),
      OutlinedButton(
        onPressed: busy || selected == null ? null : () => start(true),
        child: Text(
          !auto
              ? 'Передать'
              : both
              ? 'Ожидать'
              : 'Автопередача',
        ),
      ),
      FilledButton(
        onPressed: busy || selected == null ? null : () => start(false),
        child: Text(
          !auto
              ? 'Получить'
              : both
              ? 'Подключиться'
              : 'Автоприём',
        ),
      ),
    ],
  );
}
