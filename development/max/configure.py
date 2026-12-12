"""Configure the upstream MAX DigiD mock without a TVS connection."""
from configparser import ConfigParser
from pathlib import Path
import json
import secrets
import subprocess

issuer = "https://127.0.0.1:8006"
config = ConfigParser()
config.read("max.conf.example")
config["app"].update(
    external_base_url=issuer, redirect_type="http", loglevel="warning",
    user_authentication_sym_key=secrets.token_hex(32),
)
config["redis"]["host"] = "max-redis"
config["saml"]["identity_providers_base_path"] = "empty"
Path("empty").mkdir(exist_ok=True)
config["oidc"].update(
    issuer=issuer, subject_id_hash_salt=secrets.token_hex(32),
    certificates_directory="empty", rsa_private_key="max.key", rsa_private_key_crt="max.crt",
)
config["jwe"].update(jwe_sign_priv_key_path="max.key", jwe_sign_crt_path="max.crt")
config["jwt"].update(session_jwt_sign_priv_key_path="max.key", session_jwt_sign_crt_path="max.crt")
subprocess.run([
    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=MAX-dev",
    "-out", "max.crt", "-keyout", "max.key",
], check=True, stderr=subprocess.DEVNULL)
with open("max.conf", "w") as file:
    config.write(file)

for name in ["static/version.json", "login_methods.json", "json_schema.json"]:
    Path(name).write_bytes(Path(name + ".example").read_bytes())

# Both mock pages use standalone scripts, so no private npm packages are needed.
Path("static/mock.css").touch()
manifest = {"resources/css/app.scss": {"file": "/static/mock.css"}}
for script in ["submit.js", "mock_redirect.js"]:
    source = "resources/js/" + script
    Path("static", script).write_bytes(Path(source).read_bytes())
    manifest[source] = {"file": "/static/" + script}
Path("static/assets").mkdir(exist_ok=True)
Path("static/assets/manifest.json").write_text(json.dumps(manifest))
