ARCHIVE_LIMIT = 64


def can_archive(size):
    return size <= ARCHIVE_LIMIT
