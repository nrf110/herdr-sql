import hashlib
from pathlib import Path

import keyring


def identity(profile):
    return tuple(profile.get(key) for key in ('engine', 'host', 'port', 'database', 'user'))


class Credentials:
    def __init__(self, directory):
        digest = hashlib.sha256(str(Path(directory).resolve()).encode()).hexdigest()
        self.service = f'Herdr SQL {digest}'

    def get(self, source):
        return keyring.get_password(self.service, source)

    def set(self, source, password):
        if password:
            keyring.set_password(self.service, source, password)
        elif self.get(source) is not None:
            keyring.delete_password(self.service, source)
