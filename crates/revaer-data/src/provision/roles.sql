DO $roles$
DECLARE
    login record;
BEGIN
    FOR login IN
        SELECT * FROM (VALUES
            (current_setting('revaer_provision.owner'), current_setting('revaer_provision.owner_password')),
            (current_setting('revaer_provision.runtime'), current_setting('revaer_provision.runtime_password'))
        ) AS logins(name, password)
    LOOP
        IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = login.name) THEN
            EXECUTE format('CREATE ROLE %I NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', login.name);
        END IF;
        EXECUTE format('ALTER ROLE %I LOGIN PASSWORD %L', login.name, login.password);
    END LOOP;
END;
$roles$;
