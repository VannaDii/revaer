-- Only a login that can become the owner may create a database for it. A
-- superuser already can; any other admin gets that right until the owner is disabled.
DO $grant$
BEGIN
    IF NOT pg_catalog.pg_has_role(current_user, current_setting('revaer_provision.owner'), 'SET') THEN
        EXECUTE format('GRANT %I TO CURRENT_USER WITH SET TRUE, INHERIT FALSE', current_setting('revaer_provision.owner'));
    END IF;
END;
$grant$;
