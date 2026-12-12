"""One request over SSH stdin. Run with isolated Python 3 on a POSIX host."""
import fcntl
import hashlib
import json
import os
import stat
import sys
import tempfile


def regular(path):
    info = os.lstat(path)
    if not stat.S_ISREG(info.st_mode):
        raise ValueError("Only regular files are supported")
    if info.st_size > limit:
        raise ValueError("File exceeds the SSH size limit")
    return info


def read_file(path):
    regular(path)
    with open(path, "rb") as source:
        data = source.read(limit + 1)
    if len(data) > limit:
        raise ValueError("File exceeds the SSH size limit")
    return data


def save(path):
    data = stream.read(limit + 1)
    if len(data) != request["length"] or len(data) > limit:
        raise ValueError("Incomplete or oversized SSH upload")
    info = regular(path)
    if info.st_nlink != 1 or info.st_uid != os.geteuid() or not os.access(path, os.W_OK):
        raise ValueError("Requires a writable, owned file without hard links")
    with open(path, "rb") as original:
        fcntl.flock(original, fcntl.LOCK_EX)
        with tempfile.NamedTemporaryFile(dir=os.path.dirname(path), delete=False) as temp:
            name = temp.name
            try:
                temp.write(data)
                temp.flush()
                os.fchown(temp.fileno(), -1, info.st_gid)
                os.fchmod(temp.fileno(), info.st_mode & 0o777)
                os.fsync(temp.fileno())
                current = regular(path)
                if (not os.path.samestat(info, current) or
                        current.st_ctime_ns != info.st_ctime_ns or
                        hashlib.sha256(read_file(path)).hexdigest() != request["expected"]):
                    raise ValueError("Conflict: remote file changed. Reopen before saving.")
                os.replace(name, path)
            finally:
                if os.path.exists(name):
                    os.unlink(name)
    print("saved")


def list_directory(path):
    entries = []
    with os.scandir(path) as items:
        for entry in items:
            folder = entry.is_dir(follow_symlinks=False)
            if folder or entry.is_file(follow_symlinks=False):
                entries.append(dict(name=entry.name, folder=folder))
                if len(entries) > 4096:
                    raise ValueError("Directory exceeds 4096 entries")
    entries.sort(key=lambda e: (not e["folder"], e["name"].casefold()))
    print(json.dumps(dict(path=path, entries=entries)))


stream = sys.stdin.buffer
try:
    request = json.loads(stream.readline())
    limit = request["limit"]
    path = os.path.abspath(os.path.expanduser(request["path"]))
    if request["op"] == "list":
        list_directory(path)
    elif request["op"] == "read":
        sys.stdout.buffer.write(b"file\n" + read_file(path))
    elif request["op"] == "save":
        save(path)
    else:
        raise ValueError("Unknown SSH operation")
except (OSError, ValueError, KeyError) as error:
    sys.exit(str(error))
