# Linux packages

## Proxy lifecycle

Both packages install a systemd user unit. At login, users with a Wizard config
start the service, which exits without binding if no proxy or media consumer is
enabled. The GUI can stay closed. Final removal clears Wizard's active GNOME
HTTP and HTTPS endpoints in each running user session before stopping its
service. Upgrades leave proxy settings intact.
