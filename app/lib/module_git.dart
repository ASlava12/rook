part of 'module_command.dart';

/// The guest has no command API. Only the desktop can request this fixed query.
final class GitHistoryGrant extends CommandGrant<String> {
  GitHistoryGrant(this.root);
  final String root;
  static String get executable {
    final programFiles = Platform.environment['ProgramFiles'];
    if (Platform.isWindows &&
        programFiles != null &&
        p.isAbsolute(programFiles)) {
      for (final distribution in ['ucrt64', 'mingw64']) {
        final file = p.join(
          programFiles,
          'Git',
          distribution,
          'bin',
          'git.exe',
        );
        if (File(file).existsSync()) return file;
      }
    }
    throw const FormatException('Установите Git for Windows в Program Files.');
  }

  static const query = [
    'log',
    '-20',
    '--no-show-signature',
    '--no-decorate',
    '--no-notes',
    '--format=%H %s',
    'HEAD',
    '--',
  ];
  @override
  Future<String> read(Future<bool> Function(String) approve) async {
    final git = executable;
    final metadata = p.join(root, '.git');
    if (!p.isAbsolute(root) ||
        root.startsWith(r'\\') ||
        root.contains(RegExp(r'[\x00-\x1f\u202a-\u202e\u2066-\u2069]')) ||
        FileSystemEntity.typeSync(metadata, followLinks: false) !=
            FileSystemEntityType.directory) {
      throw const FormatException(
        'Выберите корень локального репозитория с каталогом .git.',
      );
    }
    final args = [
      '--no-pager',
      '--no-lazy-fetch',
      '--no-replace-objects',
      '--git-dir=$metadata',
      '-c',
      'core.fsmonitor=false',
      '-c',
      'log.showSignature=false',
      '-c',
      'color.ui=false',
      ...query,
    ];
    return _run(
      executable: git,
      args: args,
      approve: approve,
      limit: 32768,
      failed:
          'Git не прочитал журнал. Проверьте установку Git и наличие коммита HEAD.',
      environment: const {
        'GIT_TERMINAL_PROMPT': '0',
        'GIT_OPTIONAL_LOCKS': '0',
        'GIT_CONFIG_NOSYSTEM': '1',
        'GIT_CONFIG_GLOBAL': 'NUL',
        'GIT_ALLOW_PROTOCOL': '',
        'GIT_NO_LAZY_FETCH': '1',
      },
      recheck: () {
        if (FileSystemEntity.typeSync(metadata, followLinks: false) !=
            FileSystemEntityType.directory) {
          throw const FormatException('Каталог проекта изменился.');
        }
      },
      parse: (text) {
        if (text.contains(
          RegExp(r'[\x00-\x08\x0b-\x1f\u202a-\u202e\u2066-\u2069]'),
        )) {
          throw const FormatException('В журнале есть управляющие символы.');
        }

        return text;
      },
    );
  }
}
