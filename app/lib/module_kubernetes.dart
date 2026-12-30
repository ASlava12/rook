part of 'module_monitor.dart';

final class KubernetesGrant extends NetworkGrant<List<ServiceRow>> {
  KubernetesGrant(String server, String namespace)
    : super._(_endpoint(server, namespace));
  static final _label = RegExp(r'^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$');
  static Uri _endpoint(String server, String namespace) {
    final origin = _origin(server.trim());
    if (origin.scheme != 'https') {
      throw const MonitorError('Для Kubernetes требуется HTTPS.');
    }
    if (!_label.hasMatch(namespace)) {
      throw const MonitorError('Проверьте имя пространства Kubernetes.');
    }
    return origin.replace(
      path: '/apis/apps/v1/namespaces/$namespace/deployments',
      queryParameters: {'includeObject': 'None', 'limit': '200'},
    );
  }

  @override
  String get _accept => 'application/json;as=Table;g=meta.k8s.io;v=v1';
  @override
  List<ServiceRow> _parse(Object? payload, int status) => parseTable(payload);

  static List<ServiceRow> parseTable(Object? data) {
    const invalid = MonitorError(
      'Ожидается таблица Deployment из Kubernetes API.',
    );
    if (data is! Map ||
        data['kind'] != 'Table' ||
        data['apiVersion'] != 'meta.k8s.io/v1' ||
        data['metadata'] is! Map ||
        data['columnDefinitions'] is! List ||
        data['rows'] is! List) {
      throw invalid;
    }
    if ((data['metadata']['continue'] ?? '') != '' ||
        data['rows'].length > 200) {
      throw const MonitorError(
        'Список неполный. Поддерживается до 200 Deployment в пространстве имён.',
      );
    }
    final columns = <String, int>{};
    for (final col in data['columnDefinitions']) {
      if (col is! Map || col['name'] is! String) {
        throw invalid;
      }
      final name = (col['name'] as String).toLowerCase();
      if (columns.containsKey(name)) {
        throw invalid;
      }
      columns[name] = columns.length;
    }
    if (!columns.keys.toSet().containsAll([
      'name',
      'ready',
      'up-to-date',
      'available',
    ])) {
      throw invalid;
    }
    final result = <ServiceRow>[];
    final names = <String>{};
    for (final row in data['rows']) {
      if (row is! Map ||
          row['cells'] is! List ||
          row['cells'].length != columns.length) {
        throw invalid;
      }
      Object? field(String key) => row['cells'][columns[key]!];
      final name = field('name'),
          ready = field('ready'),
          updated = field('up-to-date'),
          available = field('available');
      if (name is! String ||
          name.length > 253 ||
          !name.split('.').every(_label.hasMatch) ||
          !names.add(name) ||
          ready is! String ||
          !RegExp(r'^[0-9]{1,10}/[0-9]{1,10}$').hasMatch(ready) ||
          updated is! int ||
          updated < 0 ||
          updated > 2147483647 ||
          available is! int ||
          available < 0 ||
          available > 2147483647) {
        throw invalid;
      }
      final n = ready.split('/').map(int.parse).toList();
      result.add(
        ServiceRow(
          name,
          'Готово $ready',
          'Актуально $updated · доступно $available',
          n.first != n.last || updated != n.last || available != n.last,
        ),
      );
    }
    result.sort(
      (a, b) => a.attention == b.attention
          ? a.name.compareTo(b.name)
          : a.attention
          ? -1
          : 1,
    );
    return List.unmodifiable(result);
  }
}
