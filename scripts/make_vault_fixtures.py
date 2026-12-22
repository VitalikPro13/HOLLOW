"""Writes vault_download_mixed.json's fixtures into build/vault_fixtures.

  vault-report.pdf  about 1 MB: an openable one-page PDF, padded with random bytes.
  vault-clip.mp4    about 25 MB, 40 s of 1280x720 noise: near the 34 MB send limit, so a
                    phone that reads a saved video whole would show it.

The clip needs an ffmpeg with libx264 on PATH.
"""
import pathlib
import random
import subprocess

OUT = pathlib.Path(__file__).resolve().parent.parent / "build" / "vault_fixtures"


def pdf():
    text = b"BT /F1 24 Tf 72 720 Td (Vault report) Tj ET"
    noise = random.Random(206).randbytes(1024 * 1024)
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R"
        b" /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n" % len(text) + text + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Length %d >>\nstream\n" % len(noise) + noise + b"\nendstream",
    ]
    out, offsets = b"%PDF-1.4\n", []
    for n, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % n + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % o for o in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    (OUT / "vault-report.pdf").write_bytes(out)


def clip():
    subprocess.run(
        ["ffmpeg", "-y", "-loglevel", "error", "-f", "lavfi", "-i",
         "testsrc2=size=1280x720:rate=30:duration=40,noise=alls=20:allf=t",
         "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
         "-b:v", "5M", "-maxrate", "5M", "-bufsize", "5M", "-movflags", "+faststart",
         str(OUT / "vault-clip.mp4")], check=True)


OUT.mkdir(parents=True, exist_ok=True)
pdf()
clip()
for f in sorted(OUT.iterdir()):
    print(f.name, f.stat().st_size)
