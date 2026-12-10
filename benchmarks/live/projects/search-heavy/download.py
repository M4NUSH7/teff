from limits import DOWNLOAD_LIMIT


def handle_download(size):
    return size <= DOWNLOAD_LIMIT
