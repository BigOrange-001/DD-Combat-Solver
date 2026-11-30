"""Path checks shared by the Steam launcher and panel."""

def no_redirect(path):
    path = path.absolute()
    for part in [path, *path.parents]:
        if part.is_symlink() or part.is_junction():
            raise RuntimeError(f"Redirected path rejected: {part}")
