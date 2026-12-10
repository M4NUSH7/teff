from limits import UPLOAD_LIMIT


def handle_upload(size):
    return size <= UPLOAD_LIMIT
