"""unpack.py id1 out: writes the files of the pakfiles in id1, and those beside them, one by one, so
that a browser loads only what it needs. Later pakfiles and loose files come first, as in the game."""
import pathlib, shutil, struct, sys

source, out = map(pathlib.Path, sys.argv[1:])
out = out.resolve()


def target(name):
    path = (out / name).resolve()
    if not path.is_relative_to(out):
        raise SystemExit(f"{name!r} leads out of the directory")
    path.parent.mkdir(parents=True, exist_ok=True)
    return path


for pak in sorted(source.glob("*.pak")):
    data = pak.read_bytes()
    magic, start, size = struct.unpack_from("<4sii", data)
    if magic != b"PACK":
        raise SystemExit(f"{pak} is no pakfile")
    for name, at, length in struct.iter_unpack("<56sii", data[start : start + size]):
        name = name.split(b"\0")[0].decode("latin-1").replace("\\", "/").lower()
        target(name).write_bytes(data[at : at + length])
for file in source.rglob("*"):
    if file.is_file() and file.suffix != ".pak":
        shutil.copyfile(file, target(file.relative_to(source).as_posix().lower()))
