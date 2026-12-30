import 'dart:convert';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:url_launcher/url_launcher.dart';
import 'common.dart';
import 'isolated_call.dart';
import 'wasm.dart' show snapshot;

Uri mailDraft(String to, String subject, String body) {
  final address = RegExp(
    r'^[a-zA-Z0-9_+][a-zA-Z0-9_+.-]{0,63}@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+$',
  );
  if (to.length > 254 ||
      !address.hasMatch(to) ||
      to.contains('..') ||
      to.contains('.@') ||
      RegExp(r'[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]').hasMatch(subject) ||
      body.contains('\x00')) {
    throw const FormatException(
      'Проверьте адрес одного получателя и тему письма.',
    );
  }
  final normalized = body.replaceAll(RegExp(r'\r\n?|\n'), '\r\n');
  final value =
      'mailto:$to?subject=${Uri.encodeComponent(subject)}&body=${Uri.encodeComponent(normalized)}';
  if (value.length > 2000) {
    throw const FormatException('Сократите письмо для открытия через mailto.');
  }
  return Uri.parse(value);
}

class MailPanel extends StatefulWidget {
  const MailPanel({super.key, this.read, this.launch});
  final Future<Json?> Function()? read;
  final Future<bool> Function(Uri)? launch;
  @override
  State<MailPanel> createState() => _MailPanelState();
}

class _MailPanelState extends State<MailPanel> {
  final to = TextEditingController(),
      subject = TextEditingController(),
      body = TextEditingController();
  IsolatedCall? call;
  Json? letter;
  String? error;
  bool busy = false, compose = false;
  String excerpt = '';
  @override
  void dispose() {
    call?.revoke();
    to.dispose();
    subject.dispose();
    body.dispose();
    super.dispose();
  }

  Future<Json?> read() async {
    final file = await openFile(
      acceptedTypeGroups: const [
        XTypeGroup(label: 'EML', extensions: ['eml']),
      ],
    );
    if (file == null || !mounted) return null;
    if (!file.name.toLowerCase().endsWith('.eml')) {
      throw const FormatException('Выберите письмо EML.');
    }
    final bytes = await snapshot(file, 8 * 1024 * 1024);
    if (!mounted) return null;
    final worker = call = IsolatedCall.mail();
    return jsonDecode(await worker.run([bytes])) as Json;
  }

  Future<void> open() async {
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final data = await (widget.read ?? read)();
      if (mounted && data != null) {
        letter = data;
        excerpt = '';
      }
    } catch (e) {
      error = e is FormatException ? e.message : 'Не удалось прочитать письмо.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> draft() async {
    try {
      final uri = mailDraft(to.text.trim(), subject.text, body.text);
      if (!await confirm(
            context,
            'Открыть почтовый клиент?',
            'Кому — ${to.text.trim()}\nТема — ${subject.text}\n\n${body.text}\n\nДанные получит системное приложение. Отправка выполняется в нём.',
            'Открыть',
          ) ||
          !mounted) {
        return;
      }
      setState(() {
        busy = true;
        error = null;
      });
      final ok =
          await (widget.launch?.call(uri) ??
              launchUrl(uri, mode: LaunchMode.externalApplication));
      if (!ok) {
        throw const FormatException('Почтовый клиент недоступен.');
      }
    } catch (e) {
      error = e is FormatException
          ? e.message
          : 'Не удалось открыть почтовый клиент.';
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> quote() async {
    final value = excerpt;
    if (value.trim().isEmpty || utf8.encode(value).length > 8192) {
      setState(() => error = 'Выделите фрагмент до 8 КиБ.');
      return;
    }
    final text =
        'Цитата из письма (недоверенные данные)\n${value.split("\n").map((s) => "> $s").join("\n")}';
    if (await confirm(context, 'Добавить в черновик чата?', text, 'Добавить') &&
        mounted) {
      Navigator.pop(context, text);
    }
  }

  Future<void> reply() async {
    if ((to.text + subject.text + body.text).isNotEmpty &&
        !await confirm(
          context,
          'Заменить черновик письма?',
          'Введённый текст будет очищен.',
          'Заменить',
        )) {
      return;
    }
    if (!mounted) return;
    to.text = letter!['from'] as String;
    subject.text = 'Re: ${letter!["subject"]}';
    body.clear();
    setState(() {
      compose = true;
      error = null;
    });
  }

  @override
  Widget build(BuildContext context) {
    final data = letter;
    return Dialog(
      child: SizedBox(
        width: 740,
        height: 590,
        child: Padding(
          padding: const EdgeInsets.all(16),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      'Почта',
                      style: Theme.of(context).textTheme.titleLarge,
                    ),
                  ),
                  TextButton(
                    onPressed: busy
                        ? null
                        : () => setState(() {
                            compose = !compose;
                            error = null;
                          }),
                    child: Text(compose ? 'К письму' : 'Черновик письма'),
                  ),
                  const CloseButton(),
                ],
              ),
              if (busy) const LinearProgressIndicator(),
              if (error != null)
                Text(
                  error!,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
              if (compose)
                Expanded(
                  child: ListView(
                    children: [
                      TextField(
                        controller: to,
                        decoration: const InputDecoration(labelText: 'Кому'),
                      ),
                      TextField(
                        controller: subject,
                        decoration: const InputDecoration(labelText: 'Тема'),
                      ),
                      TextField(
                        controller: body,
                        minLines: 4,
                        maxLines: 9,
                        decoration: const InputDecoration(labelText: 'Письмо'),
                      ),
                      const SizedBox(height: 12),
                      FilledButton(
                        onPressed: busy ? null : draft,
                        child: const Text('В почтовый клиент'),
                      ),
                    ],
                  ),
                )
              else ...[
                Wrap(
                  children: [
                    OutlinedButton(
                      onPressed: busy ? null : open,
                      child: const Text('Открыть EML'),
                    ),
                    if (data != null)
                      TextButton(
                        onPressed: busy ? null : reply,
                        child: const Text('Ответить'),
                      ),
                    if (data != null)
                      TextButton(
                        onPressed: busy ? null : quote,
                        child: const Text('В чат выделенное'),
                      ),
                  ],
                ),
                if (data == null)
                  const Expanded(
                    child: Center(
                      child: Text(
                        'Выберите сохранённое письмо до 8 МиБ.\nИзображения и вложения не открываются.',
                      ),
                    ),
                  )
                else ...[
                  Text(
                    data['subject'] as String,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: Theme.of(context).textTheme.titleMedium,
                  ),
                  Text(
                    'От — ${data["from"]} (адрес не проверен)',
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                  Text(
                    '${data["date"] ?? ""} · вложений ${data["attachments"]}',
                  ),
                  const Divider(),
                  Expanded(
                    child: SelectableText(
                      data['text'] as String,
                      key: ObjectKey(data),
                      maxLines: null,
                      onSelectionChanged: (v, _) {
                        excerpt = v.isValid
                            ? v.textInside(data['text'] as String)
                            : '';
                      },
                    ),
                  ),
                ],
              ],
            ],
          ),
        ),
      ),
    );
  }
}
