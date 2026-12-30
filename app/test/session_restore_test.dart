import 'package:flutter_test/flutter_test.dart';
import 'package:rook_app/local_api.dart';

void main() {
  test('Only visible root sessions in this project can be restored', () {
    const id = '01MB0PT85CTJKQ9KCB0VAV1532';
    final sessions = projectSessions([
      {'id': id, 'workspace': 'project'},
      {'id': 'child', 'workspace': 'project', 'parent': id},
      {'id': 'other', 'workspace': 'project2'},
      {'id': 'unknown'},
    ], 'project');
    expect(sessions.single['id'], id);
    expect(bookmarkedSession(sessions, id), id);
    expect(bookmarkedSession(sessions, null), isNull);
    expect(bookmarkedSession([], id), isNull);
    for (final bad in [
      '../history',
      '',
      '01MB0PT85CTJKQ9KCB0VAV153U',
      '81MB0PT85CTJKQ9KCB0VAV1532',
    ]) {
      expect(
        bookmarkedSession([
          {'id': bad},
        ], bad),
        isNull,
      );
    }
  });
}
