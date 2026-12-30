import 'package:flutter/material.dart';

class SecretPrompt extends StatefulWidget {
  const SecretPrompt({
    super.key,
    required this.title,
    required this.destination,
    required this.label,
  });
  final String title, destination, label;
  @override
  State<SecretPrompt> createState() => SecretPromptState();
}

class SecretPromptState extends State<SecretPrompt> {
  final field = TextEditingController();
  @override
  void dispose() {
    field.clear();
    field.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => AlertDialog(
    title: Text(widget.title),
    scrollable: true,
    content: SizedBox(
      width: 480,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(widget.destination),
          const SizedBox(height: 12),
          TextField(
            controller: field,
            autofocus: true,
            obscureText: true,
            autocorrect: false,
            enableSuggestions: false,
            enableIMEPersonalizedLearning: false,
            autofillHints: null,
            decoration: InputDecoration(labelText: widget.label),
          ),
        ],
      ),
    ),
    actions: [
      TextButton(
        onPressed: () => Navigator.pop(context),
        child: const Text('Отмена'),
      ),
      FilledButton(
        onPressed: () {
          final text = field.text;
          field.clear();
          Navigator.pop(context, text);
        },
        child: const Text('Передать'),
      ),
    ],
  );
}
