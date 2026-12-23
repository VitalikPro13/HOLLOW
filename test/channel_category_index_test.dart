import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';

void main() {
  const town = CategoryItem('Town'), cove = CategoryItem('Cove');
  const room = ChannelItem('c1');
  final gone = throwsA(isA<FriendlyException>());

  test('a category stays the one its dialog names', () {
    expect(categoryIndexOf([town, room, cove], 2, 'Cove'), 2);
    expect(categoryIndexOf([cove, town, room], 2, 'Cove'), 0);
    // Two of a name: the one in place, else nobody can tell which was meant.
    expect(categoryIndexOf([cove, room, cove], 2, 'Cove'), 2);
    expect(() => categoryIndexOf([cove, cove, room], 2, 'Cove'), gone);
    expect(() => categoryIndexOf([town, room], 1, 'Cove'), gone);
    expect(() => categoryIndexOf([], 3, 'Cove'), gone);
  });
}
