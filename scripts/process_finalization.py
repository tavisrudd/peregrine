"""Ordered completion of owned measurement processes."""


def finalize(owner, stop, wait, collect, cleanup):
    """End measured work, collect evidence, then release ownership once."""
    previous = getattr(owner, "_finalization_result", None)
    if previous is not None:
        ok, result = previous
        if not ok:
            raise result
        return result
    completed = False
    try:
        try:
            stop()
            result = collect(wait())
            completed = True
        finally:
            cleanup(completed)
    except BaseException as error:
        owner._finalization_result = (False, error)
        raise
    owner._finalization_result = (True, result)
    return result
