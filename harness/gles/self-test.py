"""Render a 2x2 image per eye and check all 32 output floats."""
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

runner, libraries, *options = sys.argv[1:]
shader = Path(__file__).with_suffix(".glsl").resolve()
with tempfile.TemporaryDirectory() as directory:
    output = Path(directory) / "pixels"
    job = Path(directory) / "test.job"
    payload = Path(directory) / "payload"
    payload.write_bytes(struct.pack("<3f", 0, 0.125, 0.125))
    job.write_text(f"""draw
program "{shader}"
output "{output}"
size 2 2
multiview 1
instances 1
indices 6 0 1 2 2 1 3
attr position 4 -1 -1 0 1  1 -1 0 1  -1 0 0 1  1 0 0 1
clear -1 -2 -3 -4
depth lequal 1
block Values 0000803e000000000000000000000000
ssbo 3 0000003f
uniform offsets float 1 2 file "{payload}" 4 8
uniform signedValues int 2 1 ffffffff 00000001
uniform unsignedValue uint 1 1 00000002
texture sampleColor 2d RGBA32F 1 1 1 point clamp plain 0000403f000000000000000000000000
texture sampleDepth 2d DEPTH32F 1 1 1 point clamp compare 0000003f
end
""")
    subprocess.run([runner, libraries, *options, str(job)], check=True)
    actual = struct.unpack("<32f", output.read_bytes())
    clear = (-1, -2, -3, -4)
    expected = (
        (0.25, 0.5, 0.75, 1) * 2 + clear * 2
        + (1.25, 0.5, 0.75, 1) * 2 + clear * 2
    )
    if actual != expected:
        raise SystemExit(f"unexpected output: {actual}")
    print(f"PASS: {len(actual)} floats, bottom row first, eye 0 then eye 1")
    print(f"eye 0 bottom pixel: {actual[:4]}; eye 1 bottom pixel: {actual[16:20]}")

    bad_shader = Path(directory) / "bad.glsl"
    bad_output = Path(directory) / "failed-pixels"
    bad_shader.write_text(shader.read_text().replace("gl_Position = position;", "badSyntax;"))
    bad_output.write_bytes(output.read_bytes())
    good_job = job.read_text()
    bad_job = good_job.replace(str(shader), str(bad_shader)).replace(str(output), str(bad_output))
    job.write_text(bad_job + good_job)
    output.unlink()
    command = [runner, libraries, *options, str(job)]
    failed = subprocess.run(command, capture_output=True, text=True)
    if (failed.returncode != 1 or "draw 1 compile:" not in failed.stderr
            or bad_output.read_bytes() or struct.unpack("<32f", output.read_bytes()) != expected):
        raise SystemExit(f"failure isolation check failed: {failed.stderr}")
    job.write_text(good_job.replace("ssbo 3 0000003f\n", ""))
    missing = subprocess.run(command, capture_output=True, text=True)
    if (missing.returncode != 1 or "missing storage buffer binding 3" not in missing.stderr
            or output.read_bytes()):
        raise SystemExit(f"missing storage check failed: {missing.stderr}")
    print("PASS: draws with missing resources fail without producing pixels")
    print("PASS: a bad shader logs its compile error, clears stale output, and allows the next draw")

    # Compile mode ignores resource and output requirements.
    job.write_text(f'draw\nprogram "{shader}"\nend\n')
    subprocess.run([runner, libraries, *options, "--compile-only", str(job)], check=True)
