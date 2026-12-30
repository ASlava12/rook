import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/common.dart';
import 'package:rook_app/mobile.dart';

const receipt = '01M8W54XSRXQZHA3F63RFTZZ84';

class Phone {
  final Json host = {
    'id': 'phone',
    'host': '127.0.0.1',
    'port': 9030,
    'name': 'Home PC',
    'tasks': [],
  };
  final List<Json> submissions = [], lookups = [];
  bool tasks = true, supported = true;
  String mode = 'found';
  String? saved;
  Future<dynamic> dispatch(MethodCall call) async {
    switch (call.method) {
      case 'historyRead':
        return saved ?? jsonEncode([host]);
      case 'historyWrite':
        saved = call.arguments;
        return null;
      case 'sessions':
        return jsonEncode({
          'enabled': false,
          'tasks': tasks,
          if (supported) 'receipt_lookup': true,
        });
      case 'submit':
        final body = jsonDecode(call.arguments['body']) as Json;
        submissions.add(body);
        if (submissions.length == 1) {
          throw PlatformException(code: 'offline');
        }
        return jsonEncode({'duplicate': true, 'receipt': receipt});
      case 'query':
        final body = jsonDecode(call.arguments['body']) as Json;
        if (body['action'] == 'status') {
          if (body['receipt'] != receipt && mode == 'stale') {
            throw PlatformException(code: 'missing');
          }
          return jsonEncode({
            'receipt': body['receipt'],
            'status': 'completed',
            'iterations': 1,
            'tokens': 40,
          });
        }
        lookups.add(body);
        return jsonEncode({
          ...body,
          if (mode == 'wrong') 'request_id': 'wrong',
          'receipt': mode == 'missing'
              ? null
              : mode == 'invalid'
              ? 'bad'
              : receipt,
        });
    }
    throw StateError(call.method);
  }

  Future<void> start(WidgetTester tester) async {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(wire, dispatch);
    addTearDown(() => messenger.setMockMethodCallHandler(wire, null));
    await tester.pumpWidget(const MaterialApp(home: Mobile()));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Home PC'));
    await tester.pumpAndSettle();
  }
}

Future<void> refresh(WidgetTester tester) async {
  await tester.tap(find.byIcon(Icons.refresh));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets(
    'Lost ACK after submission is recovered from history on restart with no resubmission',
    (tester) async {
      final phone = Phone();
      await phone.start(tester);
      await tester.enterText(find.byType(TextField), 'Review project');
      await tester.tap(find.byTooltip('Отправить'));
      await tester.pumpAndSettle();
      expect(find.text('Получение не подтверждено'), findsOneWidget);
      expect(phone.submissions, hasLength(1));
      final pending = phone.submissions.single;
      expect(jsonDecode(phone.saved!).first['pending'], pending);
      await tester.pumpWidget(const SizedBox());
      await phone.start(tester);
      expect(phone.lookups, [
        {
          'request_id': pending['request_id'],
          'expires_at': pending['expires_at'],
        },
      ]);
      expect(phone.submissions, hasLength(1));
      expect(find.text('Review project'), findsOneWidget);
      final stored = jsonDecode(phone.saved!).first;
      expect(stored.containsKey('pending'), isFalse);
      expect(stored['tasks'].single['status'], 'completed');
      expect(stored['tasks'].single['receipt'], receipt);
      await refresh(tester);
      expect(phone.lookups, hasLength(1));
    },
  );
  testWidgets(
    'Expired request is checked only when allowed, unmatched replies never clear it',
    (tester) async {
      final phone = Phone()..tasks = false;
      phone.host['pending'] = {
        'request_id': 'cd' * 16,
        'expires_at': 1,
        'text': 'Long task',
      };
      await phone.start(tester);
      expect(phone.lookups, isEmpty);
      phone.tasks = true;
      phone.supported = false;
      await refresh(tester);
      expect(phone.lookups, isEmpty);
      expect(find.textContaining('ПК не поддерживает'), findsOneWidget);
      phone.supported = true;
      for (final mode in ['missing', 'wrong', 'invalid']) {
        phone.mode = mode;
        await refresh(tester);
        expect(find.text('Получение не подтверждено'), findsOneWidget);
        expect(find.byIcon(Icons.replay), findsNothing);
        expect(phone.saved, isNull);
      }
      await tester.tap(find.byIcon(Icons.edit));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Отмена'));
      await tester.pumpAndSettle();
      expect(phone.saved, isNull);
      phone.mode = 'found';
      await refresh(tester);
      expect(find.text('Long task'), findsOneWidget);
      expect(phone.submissions, isEmpty);
    },
  );
  testWidgets(
    'Explicit retry reuses the saved request and cannot create a second card',
    (tester) async {
      final phone = Phone()..mode = 'missing';
      await phone.start(tester);
      await tester.enterText(find.byType(TextField), 'Task');
      await tester.tap(find.byTooltip('Отправить'));
      await tester.pumpAndSettle();
      await refresh(tester);
      expect(phone.submissions, hasLength(1));
      await tester.pump(const Duration(seconds: 5));
      await tester.pumpAndSettle();
      await tester.tap(find.byIcon(Icons.replay));
      await tester.pumpAndSettle();
      expect(phone.submissions, hasLength(2));
      expect(phone.submissions.first, phone.submissions.last);
      expect(jsonDecode(phone.saved!).first['tasks'], hasLength(1));
    },
  );
  testWidgets('One stale task does not disable other tasks', (tester) async {
    final phone = Phone()..mode = 'stale';
    phone.host['tasks'] = [
      {
        'receipt': '01M8W54XSRXQZHA3F63RFTZZ81',
        'text': 'Old',
        'status': 'pending',
      },
      {'receipt': receipt, 'text': 'New', 'status': 'pending'},
    ];
    await phone.start(tester);
    expect(find.text('Показан последний известный статус'), findsOneWidget);
    expect(find.text('Результат'), findsOneWidget);
    expect(find.byTooltip('Отправить'), findsOneWidget);
    phone.mode = 'found';
    await refresh(tester);
    expect(find.text('Показан последний известный статус'), findsNothing);
    expect(find.text('Результат'), findsNWidgets(2));
  });
}
