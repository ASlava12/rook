import 'package:desktop_drop/desktop_drop.dart';
import 'dart:async';
import 'dart:io';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/desktop.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:shared_preferences_platform_interface/in_memory_shared_preferences_async.dart';
import 'package:shared_preferences_platform_interface/shared_preferences_async_platform_interface.dart';

class FakeSocket extends StreamView<dynamic> implements WebSocket {
  FakeSocket(this.inbox) : super(inbox.stream);
  final StreamController<dynamic> inbox;
  final sent = <Json>[];
  @override
  void add(dynamic data) => sent.add(jsonDecode(data));
  @override
  Future<void> close([int? code, String? reason]) => inbox.close();
  @override
  dynamic noSuchMethod(Invocation i) => super.noSuchMethod(i);
}

void main() {
  testWidgets(
    'Desktop keeps independent drafts, running agents and approvals across panes',
    (t) async {
      final previous = SharedPreferencesAsyncPlatform.instance;
      SharedPreferencesAsyncPlatform.instance =
          InMemorySharedPreferencesAsync.empty();
      addTearDown(() {
        SharedPreferencesAsyncPlatform.instance = previous;
        t.view.resetPhysicalSize();
        t.view.resetDevicePixelRatio();
      });
      t.view.devicePixelRatio = 1;
      t.view.physicalSize = const Size(1320, 800);
      await SharedPreferencesAsync().setString(
        'folder',
        Directory.current.path,
      );
      final sockets = <FakeSocket>[];
      await t.pumpWidget(
        MaterialApp(
          home: Desktop(
            daemon: (_) async => 'http://127.0.0.1:1234',
            read: (_, route) async => route == 'team-roles'
                ? {
                    'roles': <String, dynamic>{
                      'qa': {
                        'max_tokens': 12000,
                        'max_steps': 4,
                        'model': 'review',
                        'tools': ['read_file'],
                      },
                    },
                  }
                : {'items': <Json>[]},
            socket: (_) async {
              final socket = FakeSocket(StreamController<dynamic>());
              sockets.add(socket);
              return socket;
            },
          ),
        ),
      );
      await t.pumpAndSettle();
      final fields = find.descendant(
        of: find.byType(Compose),
        matching: find.byType(TextField),
      );
      Future<void> ctrl(LogicalKeyboardKey key) async {
        await t.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
        await t.sendKeyEvent(key);
        await t.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
        await t.pumpAndSettle();
      }

      await t.enterText(fields, 'draft A');
      await t.tap(find.byTooltip('Модули · Ctrl+Shift+M'));
      await t.pumpAndSettle();
      final search = find.widgetWithText(
        TextField,
        'Поиск по названию или задаче',
      );
      await t.enterText(search, 'MCP');
      await t.pumpAndSettle();
      expect(find.text('Откройте существующий чат'), findsOneWidget);
      await t.enterText(search, 'whisper');
      await t.pumpAndSettle();
      await t.tap(find.text('Диктовка'));
      await t.pumpAndSettle();
      expect(find.text('Включить микрофон'), findsOneWidget);
      await t.tap(find.text('Отмена'));
      await t.pumpAndSettle();
      await t.tap(find.byTooltip('Модули · Ctrl+Shift+M'));
      await t.pumpAndSettle();
      await t.enterText(search, 'git wasm');
      await t.testTextInput.receiveAction(TextInputAction.done);
      await t.pumpAndSettle();
      expect(find.text('Сводка коммитов'), findsOneWidget);
      await t.tap(find.byType(CloseButton).last);
      await t.pumpAndSettle();
      expect(find.text('draft A'), findsOneWidget);
      expect(sockets.first.sent, isEmpty);
      await t.tap(find.byTooltip('Команда и роли'));
      await t.pumpAndSettle();
      await t.enterText(find.widgetWithText(TextField, 'Имя доски'), 'release');
      await t.tap(find.text('qa'));
      await t.pumpAndSettle();
      expect(find.textContaining('Модель review'), findsOneWidget);
      await t.tap(find.text('Выбрать'));
      await t.pumpAndSettle();
      expect(find.textContaining('release / qa'), findsOneWidget);
      await t.tap(fields);
      await ctrl(LogicalKeyboardKey.keyT);
      expect(find.textContaining('release / qa'), findsNothing);
      expect(sockets, hasLength(2));
      await t.enterText(fields, 'draft B');
      await ctrl(LogicalKeyboardKey.tab);
      expect(find.text('draft A'), findsOneWidget);
      await t.tap(find.byTooltip('Отправить'));
      await t.pumpAndSettle();
      expect(sockets.first.sent.single['text'], 'draft A');
      expect(sockets.first.sent.single['options'], {
        'team': {'name': 'release', 'role': 'qa'},
      });
      expect(find.textContaining('release / qa'), findsNothing);
      await ctrl(LogicalKeyboardKey.keyW);
      expect(sockets.first.inbox.isClosed, isFalse);
      await ctrl(LogicalKeyboardKey.tab);
      expect(find.text('draft B'), findsOneWidget);
      sockets.first.inbox.add(
        jsonEncode({
          'type': 'approval',
          'id': 'A',
          'tool': 'read_file',
          'action': 'read a',
        }),
      );
      await t.pumpAndSettle();
      expect(find.byType(AlertDialog), findsNothing);
      expect(find.text('Проверить действие'), findsNothing);
      await t.tap(find.byTooltip('Разделить экран'));
      await t.pumpAndSettle();
      expect(fields, findsNWidgets(2));
      await t.drag(find.byIcon(Icons.drag_indicator), const Offset(300, 0));
      await t.pumpAndSettle();
      await t.tap(find.text('Проверить действие'));
      await t.pumpAndSettle();
      await t.tap(find.text('Разрешить один раз'));
      await t.pumpAndSettle();
      expect(sockets.first.sent.last, {
        'type': 'approval',
        'id': 'A',
        'decision': 'once',
      });
      expect(sockets.last.sent, isEmpty);
      t.view.physicalSize = const Size(800, 720);
      await t.pumpAndSettle();
      expect(fields, findsOneWidget);
      await ctrl(LogicalKeyboardKey.tab);
      expect(find.text('draft B'), findsOneWidget);
      await ctrl(LogicalKeyboardKey.keyW);
      await t.tap(find.text('Закрыть вкладку'));
      await t.pumpAndSettle();
      expect(sockets.last.inbox.isClosed, isTrue);
      expect(sockets.first.inbox.isClosed, isFalse);
      await t.pumpWidget(const SizedBox());
      await t.pumpAndSettle();
      expect(sockets.first.inbox.isClosed, isTrue);
    },
  );
  testWidgets(
    'reconnect updates the shelf and new tabs without losing the draft',
    (t) async {
      final previous = SharedPreferencesAsyncPlatform.instance;
      SharedPreferencesAsyncPlatform.instance =
          InMemorySharedPreferencesAsync.empty();
      addTearDown(() => SharedPreferencesAsyncPlatform.instance = previous);
      await SharedPreferencesAsync().setString(
        'folder',
        Directory.current.path,
      );
      final ports = <int>[];
      final reads = <String>[];
      final contextReads = <Uri>[];
      var origin = 'http://127.0.0.1:1234';
      late FakeSocket current;
      await t.pumpWidget(
        MaterialApp(
          home: Desktop(
            daemon: (_) async => origin,
            read: (server, route) async {
              reads.add(server);
              if (route.contains('/context?')) {
                contextReads.add(Uri.parse('$server/api/$route'));
                return {'live_tokens': 345};
              }
              return {'items': <Json>[]};
            },
            socket: (url) async {
              ports.add(url.port);
              return current = FakeSocket(StreamController<dynamic>());
            },
          ),
        ),
      );
      await t.pumpAndSettle();
      await t.enterText(
        find.descendant(
          of: find.byType(Compose),
          matching: find.byType(TextField),
        ),
        'keep',
      );
      final target = t.widget<DropTarget>(find.byType(DropTarget));
      final handle =
          target.onDragDone! as Future<void> Function(DropDoneDetails);
      await t.runAsync(
        () => handle(
          DropDoneDetails(
            files: [DropItemFile(File('pubspec.yaml').absolute.path)],
            localPosition: Offset.zero,
            globalPosition: Offset.zero,
          ),
        ),
      );
      await t.pump();
      expect(find.byType(Compose), findsNothing);
      await t.tap(find.byTooltip('Добавить путь в черновик'));
      await t.pumpAndSettle();
      expect(find.text('keep\n"pubspec.yaml"'), findsOneWidget);
      expect(current.sent, isEmpty);
      origin = 'http://127.0.0.1:4567';
      unawaited(current.close());
      await t.pumpAndSettle();
      await t.tap(find.byTooltip('Обновить'));
      await t.pumpAndSettle();
      expect(find.text('keep\n"pubspec.yaml"'), findsOneWidget);
      expect(reads.last, origin);
      await t.tap(find.byTooltip('Новая вкладка · Ctrl+T'));
      await t.pumpAndSettle();
      expect(ports, [1234, 4567, 4567]);
      const session = '01MB2XJQCA463YRD49E6730G8X';
      current.inbox.add(jsonEncode({'type': 'started', 'session': session}));
      current.inbox.add(
        jsonEncode({'type': 'context', 'used': 123, 'size': 1000}),
      );
      await t.pumpAndSettle();
      expect(contextReads, isEmpty);
      await t.tap(find.byTooltip('Контекст · 123 из 1000 токенов'));
      await t.pumpAndSettle();
      expect(find.text('345'), findsOneWidget);
      expect(contextReads.single.port, 4567);
      expect(contextReads.single.path, '/api/sessions/$session/context');
      expect(
        contextReads.single.queryParameters['workspace'],
        Directory.current.path,
      );
      await t.tap(find.text('Закрыть'));
      await t.pumpAndSettle();
      await t.pumpWidget(const SizedBox());
      await t.pumpAndSettle();
    },
  );
}
