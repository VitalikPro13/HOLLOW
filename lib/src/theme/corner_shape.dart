/// How round people's and servers' pictures are on this device (#186).
enum AvatarShape {
  square('Square'),
  soft('Soft'),
  rounder('Rounder'),
  circle('Circle');

  const AvatarShape(this.label);
  final String label;

  static AvatarShape fromKey(String? raw) =>
      values.asNameMap()[raw] ?? AvatarShape.soft;
}

/// How round pictures, videos, files and link cards in chat are on this
/// device (#186).
enum PictureShape {
  square('Square'),
  soft('Soft'),
  rounder('Rounder');

  const PictureShape(this.label);
  final String label;

  static PictureShape fromKey(String? raw) =>
      values.asNameMap()[raw] ?? PictureShape.soft;
}
