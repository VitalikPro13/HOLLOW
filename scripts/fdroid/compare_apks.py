#!/usr/bin/env python3
"""Says whether two unsigned APKs are the same file, and if not, where they part.

    compare_apks.py A.apk B.apk      exit 0 = byte for byte identical, 1 = different

The list is by zip entry, in words; diffoscope looks inside the entries it names.
"""
import hashlib
import sys
import zipfile

FIELDS = ('date_time', 'compress_type', 'create_system', 'create_version', 'extract_version',
          'flag_bits', 'external_attr', 'internal_attr', 'extra', 'comment', 'header_offset')


def main(a, b):
    raw = [open(p, 'rb').read() for p in (a, b)]
    for path, data in zip((a, b), raw):
        print(hashlib.sha256(data).hexdigest(), len(data), path)
    if raw[0] == raw[1]:
        print('IDENTICAL')
        return 0
    print('DIFFERENT')
    zips = [zipfile.ZipFile(p) for p in (a, b)]
    infos = [{i.filename: i for i in z.infolist()} for z in zips]
    names = [[i.filename for i in z.infolist()] for z in zips]
    for side, other in ((0, 1), (1, 0)):
        for name in names[side]:
            if name not in infos[other]:
                print(f'only in {(a, b)[side]}: {name}')
    common = [[n for n in names[s] if n in infos[1 - s]] for s in (0, 1)]
    if common[0] != common[1]:
        first = next(i for i, (x, y) in enumerate(zip(*common)) if x != y)
        print(f'entry order differs from entry {first}: {common[0][first]} / {common[1][first]}')
    moved = 0
    for name in common[0]:
        x, y = infos[0][name], infos[1][name]
        if x.CRC != y.CRC or x.file_size != y.file_size:
            p, q = zips[0].read(name), zips[1].read(name)
            at = next((i for i, (m, n) in enumerate(zip(p, q)) if m != n), min(len(p), len(q)))
            count = sum(m != n for m, n in zip(p, q))
            print(f'content: {name}: {len(p)} / {len(q)} bytes, {count} differ, the first at {at}')
        elif x.compress_size != y.compress_size:
            print(f'same content, other compression: {name}: {x.compress_size} / {y.compress_size}')
        for field in FIELDS:
            if getattr(x, field) != getattr(y, field):
                if field == 'header_offset':
                    moved += 1
                else:
                    print(f'{field}: {name}: {getattr(x, field)} / {getattr(y, field)}')
    if moved:
        print(f'{moved} entries sit at another offset')
    return 1


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    sys.exit(main(*sys.argv[1:]))
