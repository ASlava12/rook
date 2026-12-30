import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/mobile.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:shared_preferences_platform_interface/in_memory_shared_preferences_async.dart';
import 'package:shared_preferences_platform_interface/shared_preferences_async_platform_interface.dart';

void main() {
  for (final scenario in [
    'denied',
    'failedWrite',
    'mismatch',
    'success',
    'existing',
  ]) {
    testWidgets('Owner gate / $scenario', (tester) async {
      SharedPreferencesAsyncPlatform.instance =
          InMemorySharedPreferencesAsync.empty();
      final prefs = SharedPreferencesAsync();
      const old = '[{"id":"previous"}]';
      await prefs.setString('hosts', old);
      String? encrypted = scenario == 'existing' ? '[]' : null;
      final calls = <String>[];
      final bus = tester.binding.defaultBinaryMessenger;
      bus.setMockMethodCallHandler(wire, (call) async {
        calls.add(call.method);
        switch (call.method) {
          case 'unlock':
            return scenario != 'denied';
          case 'historyRead':
            return encrypted;
          case 'historyWrite':
            if (scenario == 'failedWrite') {
              throw PlatformException(code: 'storage');
            }
            encrypted = scenario == 'mismatch'
                ? 'broken'
                : call.arguments as String;
            return null;
          case 'isOpen':
            return true;
          default:
            throw StateError(call.method);
        }
      });
      await tester.pumpWidget(
        MaterialApp(
          builder: (_, child) => OwnerGate(child!),
          home: const Text('protected'),
        ),
      );
      expect(find.text('protected'), findsNothing);
      await tester.tap(find.text('Открыть Rook'));
      await tester.pumpAndSettle();
      if (scenario == 'denied') expect(calls, ['unlock']);
      if (scenario == 'existing') {
        expect(calls, isNot(contains('historyWrite')));
      }
      if (scenario == 'success' || scenario == 'existing') {
        expect(encrypted, scenario == 'existing' ? '[]' : old);
        expect(await prefs.getString('hosts'), isNull);
        expect(find.text('protected'), findsOneWidget);
        await bus.handlePlatformMessage(
          wire.name,
          wire.codec.encodeMethodCall(const MethodCall('locked')),
          (_) {},
        );
        await tester.pumpAndSettle();
        expect(find.text('protected'), findsNothing);
        expect(find.text('Открыть Rook'), findsOneWidget);
      } else {
        expect(await prefs.getString('hosts'), old);
        expect(find.text('protected'), findsNothing);
      }
    });
  }

  for (final result in ['verified', 'cancelled', 'locked']) {
    testWidgets('Owner gate after credential pause / $result', (tester) async {
      SharedPreferencesAsyncPlatform.instance =
          InMemorySharedPreferencesAsync.empty();
      final bus = tester.binding.defaultBinaryMessenger;
      final checked = <Map>[], sent = <Map>[];
      const scope = {'session': 's', 'epoch': 'e'};
      bus.setMockMethodCallHandler(wire, (call) async {
        switch (call.method) {
          case 'unlock':
            return true;
          case 'historyRead':
            return '[{"host":"localhost","id":"phone","name":"Office","port":9030,"pin":"key","tasks":[]}]';
          case 'isOpen':
            return checked.isEmpty || result != 'locked';
          case 'authorizeDecision':
            checked.add(call.arguments);
            tester.binding.handleAppLifecycleStateChanged(
              AppLifecycleState.inactive,
            );
            await bus.handlePlatformMessage(
              wire.name,
              wire.codec.encodeMethodCall(const MethodCall('locked')),
              (_) {},
            );
            Future<void>.delayed(const Duration(milliseconds: 100), () {
              tester.binding.handleAppLifecycleStateChanged(
                AppLifecycleState.resumed,
              );
            });
            return result != 'cancelled';
          case 'sessions':
            final body = jsonDecode(call.arguments['body']);
            switch (body['op']) {
              case 'list':
                return jsonEncode({
                  'enabled': true,
                  'can_approve': true,
                  'total': 1,
                  'items': [
                    {'title': 'Draft', ...scope, 'pending_approval': true},
                  ],
                });
              case 'info':
                return '{"enabled":true,"tasks":false}';
              case 'review':
                return jsonEncode({
                  ...scope,
                  'tool': 'write_file',
                  'arguments': '{"path":"note"}',
                  'seconds': 60,
                  'id': 'i',
                  'ticket': 't',
                });
              case 'decide':
                sent.add(call.arguments);
                return '{"ok":true,"epoch":"e","id":"i"}';
            }
        }
        throw StateError(call.method);
      });
      addTearDown(() => bus.setMockMethodCallHandler(wire, null));
      await tester.pumpWidget(
        MaterialApp(
          builder: (_, child) => OwnerGate(child!),
          home: const Mobile(),
        ),
      );
      for (final label in [
        'Открыть Rook',
        'Office',
        'Агенты и чаты',
        'Проверить действие',
        'Разрешить один раз',
        'Подтвердить',
      ]) {
        await tester.ensureVisible(find.text(label));
        await tester.tap(find.text(label));
        for (var i = 0; i < 5; i++) {
          await tester.pump(const Duration(milliseconds: 200));
        }
      }
      expect(checked, hasLength(1));
      expect(checked.single['id'], 'phone');
      expect(checked.single['pin'], 'key');
      expect(jsonDecode(checked.single['body']), {
        'op': 'decide',
        ...scope,
        'id': 'i',
        'ticket': 't',
        'allow_once': true,
      });
      expect(sent, result == 'verified' ? checked : isEmpty);
      expect(
        find.text('Открыть Rook'),
        result == 'verified' ? findsNothing : findsOneWidget,
      );
      await tester.pumpWidget(const SizedBox());
    });
  }
}
