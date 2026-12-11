"""Inventory and clear only the renderer's private caches. Never follow a link."""

import fcntl
import os
import stat
from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
from pathlib import Path

from . import save_fs as fs
from .compose import driver_cache
from .prepare import PrepareError


@dataclass(frozen=True)
class Inventory:
    entries: tuple[tuple[str, int], ...]

    @property
    def size(self):
        return sum(size for _, size in self.entries)


@contextmanager
def launch_lock(state):
    """Exclude Play/Prepare starts from the check-delete-spawn interval."""
    state.mkdir(parents=True, exist_ok=True)
    with fs.opened(state, os.O_DIRECTORY) as fd:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as e:
            raise BlockingIOError('Another launcher is starting a run or rebuilding shaders.') from e
        yield


def _walk(parent, name, mount, remove, *, directory=None):
    st = os.stat(name, dir_fd=parent, follow_symlinks=False)
    is_dir = stat.S_ISDIR(st.st_mode)
    if directory is not None and not (is_dir if directory else stat.S_ISREG(st.st_mode)):
        raise PrepareError(f'Unexpected file type for {name}; cache not cleared.')
    size = st.st_blocks * 512
    if is_dir:
        with fs.opened(name, fs.DIR, parent) as fd:
            if fs.mount_id(fd) != mount:
                raise PrepareError(f'{name} is a separate mount; cache not cleared.')
            for child in os.listdir(fd):
                size += _walk(fd, child, mount, remove)
        if remove:
            os.rmdir(name, dir_fd=parent)
    elif remove:
        os.unlink(name, dir_fd=parent)
    return size


def inspect(paths, env, protected, confirmed=None):
    """Preview without writing, or check the confirmed list again under prepare.lock."""
    cache = paths.state / 'larp-cache'
    xdg = Path(env.get('XDG_STATE_HOME') or '.')
    state = (xdg if xdg.is_absolute() else Path(env.get('HOME', '/tmp')) / '.local/state') / 'nativ64-launcher'
    if state.resolve() != paths.state.resolve():
        raise PrepareError('The extra variables redirect the runner outside the launcher state folder.')
    dirs = ['shaders', 'pipelines', *(Path(driver_cache(paths.state, card)[0][1]).name for card in ('amd', 'nvidia'))]
    files = ['prepare-files.txt', 'prepare-failed.txt', 'prepare-card.txt', 'prepare-stamp.txt']
    pipeline = cache / 'vkd3d'
    vkd3d = Path(env.get('VKD3D_SHADER_CACHE_PATH', str(pipeline))) == pipeline
    reserved = [p.resolve() for p in protected]
    if any(cache.resolve().is_relative_to(p) for p in reserved):
        raise PrepareError('The shader cache overlaps a protected folder; cache not cleared.')
    if not os.path.lexists(cache):
        if confirmed and confirmed.entries:
            raise PrepareError('The shader cache changed. Check its size and try again.')
        return Inventory(())
    with ExitStack() as stack:
        root = stack.enter_context(fs.directory(paths.state))
        fd = stack.enter_context(fs.opened('larp-cache', fs.DIR, root))
        mount = fs.mount_id(root)
        if fs.mount_id(fd) != mount:
            raise PrepareError('The shader cache is a separate mount; cache not cleared.')
        # Never replace or delete the inode on which the runner takes its flock.
        try:
            lock = stack.enter_context(fs.opened('prepare.lock', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, fd))
        except FileNotFoundError:
            lock = None
            if confirmed is not None:
                lock = os.open('prepare.lock', os.O_CREAT | os.O_EXCL | os.O_RDONLY | os.O_NOFOLLOW, 0o600, dir_fd=fd)
                stack.callback(os.close, lock)
        if lock is not None:
            if not stat.S_ISREG(os.fstat(lock).st_mode):
                raise PrepareError('Unexpected prepare.lock; cache not cleared.')
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as e:
                raise PrepareError('Another prepare holds prepare.lock; wait until it finishes.') from e
        targets = [(fd, n, n, True) for n in dirs] + [(fd, n, n, False) for n in files]
        if vkd3d and 'vkd3d' in os.listdir(fd):
            vp = stack.enter_context(fs.opened('vkd3d', fs.DIR, fd))
            if fs.mount_id(vp) != mount:
                raise PrepareError('The vkd3d cache is a separate mount; cache not cleared.')
            for stem in ('vkd3d-proton.cache', 'vkd3d-proton.nativ64-run.cache'):
                for name in (stem, stem + '.write'):
                    targets.append((vp, name, 'vkd3d/' + name, False))
        found = []
        present = []
        for parent, name, relative, directory in targets:
            path = cache.resolve() / relative
            if any(path.is_relative_to(p) or p.is_relative_to(path) for p in reserved):
                raise PrepareError(f'{relative} overlaps a protected folder; cache not cleared.')
            if name in os.listdir(parent):
                size = _walk(parent, name, mount, False, directory=directory)
                found.append((relative, size))
                present.append((parent, name, directory))
        inventory = Inventory(tuple(found))
        if confirmed is not None:
            if confirmed != inventory:
                raise PrepareError('The shader cache changed. Check its size and try again.')
            for parent, name, directory in present:
                _walk(parent, name, mount, True, directory=directory)
        return inventory
