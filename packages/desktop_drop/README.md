# desktop_drop

> Hollow fork of 0.8.4 (MixinNetwork/flutter-plugins). Only `linux/desktop_drop_plugin.cc`
> changed: a drop offering `application/vnd.portal.filetransfer` stays open until the
> FileTransfer portal has answered RetrieveFiles (asked asynchronously from the plugin), then
> falls back to `text/uri-list` if the portal fails. Upstream finished the drop first and let
> Dart ask the portal afterwards, but KDE (Dolphin) stops its transfer once the drop finishes,
> so every Dolphin drop delivered nothing (Hollow #169). One drop is open at a time: a drag that
> arrives while a portal drop is pending is refused, and the pending drop then asks for nothing more.
> The Dart `performOperation_portal` / `_resolvePortalFiles` path is kept from upstream but is
> unreachable on Linux by design: the plugin never sends a bare key to Dart. Guarded by Hollow's
> `test/desktop_drop_linux_guard_test.dart`.

[![Pub](https://img.shields.io/pub/v/desktop_drop.svg)](https://pub.dev/packages/desktop_drop)

A plugin which allows user dragging files to your flutter desktop applications.

|         |            |
|---------|------------|
| Windows | ✅          |
| Linux   | ✅          |
| macOS   | ✅          |
| Android | ✅(preview) |
| Web     | ✅          |

## Getting Started

1. Add `desktop_drop` to your `pubspec.yaml`.

```yaml
  desktop_drop: $latest_version
```

2. Then you can use `DropTarget` to receive file drop events.

```dart
class ExampleDragTarget extends StatefulWidget {
  const ExampleDragTarget({Key? key}) : super(key: key);

  @override
  _ExampleDragTargetState createState() => _ExampleDragTargetState();
}

class _ExampleDragTargetState extends State<ExampleDragTarget> {
  final List<XFile> _list = [];

  bool _dragging = false;

  @override
  Widget build(BuildContext context) {
    return DropTarget(
      onDragDone: (detail) {
        setState(() {
          _list.addAll(detail.files);
        });
      },
      onDragEntered: (detail) {
        setState(() {
          _dragging = true;
        });
      },
      onDragExited: (detail) {
        setState(() {
          _dragging = false;
        });
      },
      child: Container(
        height: 200,
        width: 200,
        color: _dragging ? Colors.blue.withOpacity(0.4) : Colors.black26,
        child: _list.isEmpty
            ? const Center(child: Text("Drop here"))
            : Text(_list.join("\n")),
      ),
    );
  }
}

```

## LICENSE

see LICENSE file
