from upload import handle_upload
from download import handle_download
from archive import can_archive

assert handle_upload(128)
assert not handle_upload(129)
assert handle_download(256)
assert not handle_download(257)
assert not can_archive(65)
