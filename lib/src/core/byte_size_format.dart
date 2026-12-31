/// A byte count for people: B, KB and MB to one decimal, GB to two.
String formatByteSize(int bytes) {
  if (bytes < 1024) return '$bytes B';
  if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KB';
  if (bytes < 1024 * 1024 * 1024) {
    return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MB';
  }
  return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GB';
}

/// How far a transfer is, both numbers in the unit [total] reads in.
String formatByteProgress(int done, int total) {
  final (unit, decimals, name) = switch (total) {
    < 1024 => (1, 0, 'B'),
    < 1024 * 1024 => (1024, 1, 'KB'),
    < 1024 * 1024 * 1024 => (1024 * 1024, 1, 'MB'),
    _ => (1024 * 1024 * 1024, 2, 'GB'),
  };
  return '${(done / unit).toStringAsFixed(decimals)} $name'
      ' / ${formatByteSize(total)}';
}
