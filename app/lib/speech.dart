import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:path/path.dart' as path;

// Fixed program. Neither chat content nor voice names enter the command line.
const _script = r'''
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$reader=[IO.StreamReader]::new([Console]::OpenStandardInput(),[Text.UTF8Encoding]::new($false))
$request=ConvertFrom-Json -InputObject ($reader.ReadLine())
Add-Type -AssemblyName System.Speech
$synth=[System.Speech.Synthesis.SpeechSynthesizer]::new()
try {
 $voices=@(foreach($v in $synth.GetInstalledVoices()){
  if($v.Enabled -and $v.VoiceInfo.Name -like 'Microsoft * Desktop'){
   @{name=$v.VoiceInfo.Name;locale=$v.VoiceInfo.Culture.Name}
  }
 })
 if($request.mode -eq 'list'){
  [Console]::Write((ConvertTo-Json -InputObject $voices -Compress))
  return
 }
 if($voices.name -cnotcontains $request.voice){throw 'Unknown voice'}
 $synth.SelectVoice($request.voice)
 $synth.Rate=$request.rate
 if($request.mode -eq 'pcm'){
  $format=[System.Speech.AudioFormat.SpeechAudioFormatInfo]::new(16000,[System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,[System.Speech.AudioFormat.AudioChannel]::Mono)
  $bytes=[IO.MemoryStream]::new()
  $synth.SetOutputToAudioStream($bytes,$format)
 }else{
  $synth.SetOutputToDefaultAudioDevice()
 }
 $closed=$reader.ReadLineAsync()
 if($closed.Wait(20)){return}
 $prompt=$synth.SpeakAsync([string]$request.text)
 while(!$prompt.IsCompleted){
  if($closed.Wait(50)){$synth.SpeakAsyncCancelAll();break}
 }
 if($bytes){$bytes.WriteTo([Console]::OpenStandardOutput())}
}finally{$synth.Dispose();if($bytes){$bytes.Dispose()}}
''';

typedef SpeechVoice = ({String name, String locale});
const speechLimit = 12000;

Future<List<SpeechVoice>> installedVoices() async {
  final job = SpeechRun();
  final data = await job
      ._invoke({'mode': 'list'})
      .timeout(
        const Duration(seconds: 12),
        onTimeout: () {
          job.stop();
          throw TimeoutException('Speech');
        },
      );
  return [
    for (final v in jsonDecode(utf8.decode(data)) as List)
      (name: v['name'] as String, locale: v['locale'] as String),
  ];
}

class SpeechRun {
  Process? _process;
  bool _stopped = false, _started = false;
  Timer? _kill;

  void stop() {
    if (_stopped) return;
    _stopped = true;
    final child = _process;
    if (child != null) {
      unawaited(child.stdin.close().catchError((Object _) {}));
      _kill = Timer(const Duration(seconds: 1), () => child.kill());
    }
  }

  Future<Uint8List> speak(
    String text,
    String voice,
    int rate, {
    bool pcm = false,
  }) {
    if (text.trim().isEmpty ||
        text.length > (pcm ? 256 : speechLimit) ||
        text.contains('\x00') ||
        rate.abs() > 5 ||
        voice.isEmpty) {
      throw const FormatException('Проверьте текст, голос и скорость.');
    }
    return _invoke({
      'mode': pcm ? 'pcm' : 'play',
      'text': text,
      'voice': voice,
      'rate': rate,
    });
  }

  Future<Uint8List> _invoke(Map<String, Object> request) async {
    if (_started) throw StateError('Speech run reused');
    _started = true;
    if (_stopped) return Uint8List(0);
    final env = Platform.environment;
    final exe = path.join(
      env['SystemRoot']!,
      'System32',
      'WindowsPowerShell',
      'v1.0',
      'powershell.exe',
    );
    final child = await Process.start(
      exe,
      [
        '-NoLogo',
        '-NoProfile',
        '-NonInteractive',
        '-EncodedCommand',
        base64Encode([
          for (final u in _script.codeUnits) ...[u & 255, u >> 8],
        ]),
      ],
      workingDirectory: path.dirname(exe),
      includeParentEnvironment: false,
      environment: {
        for (final name in [
          'SystemRoot',
          'WINDIR',
          'TEMP',
          'TMP',
          'USERPROFILE',
          'LOCALAPPDATA',
          'APPDATA',
          'ProgramFiles',
          'ProgramData',
        ])
          if (env[name] != null) name: env[name]!,
      },
    );
    _process = child;
    final output = BytesBuilder(copy: false);
    final drained = Future.wait<void>([
      child.stdout.forEach(output.add),
      child.stderr.drain<void>(),
    ]);
    unawaited(child.stdin.done.catchError((Object _) {}));
    try {
      if (_stopped) {
        child.kill();
      } else {
        child.stdin.add(utf8.encode('${jsonEncode(request)}\n'));
      }
      final code = await child.exitCode;
      await drained;
      if (!_stopped && code != 0) throw StateError('System.Speech failed');
      return output.takeBytes();
    } finally {
      _kill?.cancel();
      _process = null;
      if (!_stopped) await child.stdin.close().catchError((Object _) {});
    }
  }
}

class SpeechPanel extends StatefulWidget {
  const SpeechPanel({
    super.key,
    this.text = '',
    this.voices = installedVoices,
    this.create = SpeechRun.new,
  });
  final String text;
  final Future<List<SpeechVoice>> Function() voices;
  final SpeechRun Function() create;
  @override
  State<SpeechPanel> createState() => _SpeechPanelState();
}

class _SpeechPanelState extends State<SpeechPanel> {
  late final input = TextEditingController(text: widget.text);
  List<SpeechVoice>? voices;
  String? voice, error;
  int rate = 0;
  SpeechRun? active;
  bool stopping = false;

  @override
  void initState() {
    super.initState();
    load();
  }

  Future<void> load() async {
    try {
      final list = await widget.voices();
      if (!mounted) return;
      final lang = RegExp('[А-Яа-яЁё]').hasMatch(input.text)
          ? 'ru'
          : input.text.isEmpty
          ? Localizations.localeOf(context).languageCode
          : 'en';
      setState(() {
        voices = list;
        if (list.isEmpty) {
          error = 'Установите системный голос Microsoft Desktop в Windows.';
        } else {
          voice = list
              .firstWhere(
                (v) => v.locale.startsWith(lang),
                orElse: () => list.first,
              )
              .name;
        }
      });
    } catch (_) {
      if (mounted) {
        setState(() {
          voices = [];
          error =
              'Не удалось загрузить голоса Windows. Проверьте доступ к Windows PowerShell и System.Speech.';
        });
      }
    }
  }

  Future<void> play() async {
    final job = widget.create();
    setState(() {
      active = job;
      error = null;
    });
    try {
      await job.speak(input.text, voice!, rate);
    } catch (_) {
      if (mounted && !stopping) {
        setState(
          () => error =
              'Не удалось озвучить текст. Проверьте голос и устройство воспроизведения.',
        );
      }
    } finally {
      if (mounted) {
        setState(() {
          active = null;
          stopping = false;
        });
      }
    }
  }

  @override
  void dispose() {
    active?.stop();
    input.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final busy = active != null;
    final long = input.text.length > speechLimit;
    return AlertDialog(
      title: const Text('Синтез речи'),
      scrollable: true,
      content: SizedBox(
        width: 520,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text(
              'Воспроизведение на этом компьютере системным голосом Windows.',
            ),
            const SizedBox(height: 16),
            TextField(
              controller: input,
              minLines: 3,
              maxLines: 8,
              readOnly: busy,
              onChanged: (_) => setState(() {}),
              decoration: InputDecoration(
                labelText: 'Текст для озвучивания',
                border: const OutlineInputBorder(),
                errorText: long ? 'Сократите текст до 12 000 символов' : null,
              ),
            ),
            if (voices == null) const LinearProgressIndicator(),
            if (voice != null) ...[
              DropdownButton<String>(
                value: voice,
                isExpanded: true,
                items: [
                  for (final v in voices!)
                    DropdownMenuItem(
                      value: v.name,
                      child: Text(
                        '${v.name} · ${v.locale}',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
                onChanged: busy ? null : (v) => setState(() => voice = v),
              ),
              Row(
                children: [
                  Text('Скорость  $rate'),
                  Expanded(
                    child: Slider(
                      value: rate.toDouble(),
                      min: -5,
                      max: 5,
                      divisions: 10,
                      onChanged: busy
                          ? null
                          : (v) => setState(() => rate = v.round()),
                    ),
                  ),
                ],
              ),
            ],
            if (error != null)
              Text(
                error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Закрыть'),
        ),
        if (busy)
          FilledButton.icon(
            onPressed: stopping
                ? null
                : () {
                    setState(() => stopping = true);
                    active!.stop();
                  },
            icon: const Icon(Icons.stop),
            label: const Text('Остановить'),
          )
        else
          FilledButton.icon(
            onPressed: voice == null || long || input.text.trim().isEmpty
                ? null
                : play,
            icon: const Icon(Icons.play_arrow),
            label: const Text('Озвучить'),
          ),
      ],
    );
  }
}
