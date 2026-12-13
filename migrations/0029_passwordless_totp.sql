-- Allow accounts with 2FA enabled to opt into TOTP-only passwordless sign-in.
ALTER TABLE users ADD COLUMN passwordless_totp INTEGER NOT NULL DEFAULT 0;
