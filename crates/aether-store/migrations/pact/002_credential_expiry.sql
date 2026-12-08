CREATE INDEX pact_device_expiry_index
    ON pact_device_authorizations(expires_at);

CREATE INDEX pact_refresh_expiry_index
    ON pact_refresh_tokens(expires_at);
