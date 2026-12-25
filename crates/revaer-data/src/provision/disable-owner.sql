DO $disable$
DECLARE
    owner_name text := current_setting('revaer_provision.owner');
BEGIN
    EXECUTE format('ALTER ROLE %I NOLOGIN PASSWORD NULL', owner_name);
    -- Take back the right that creating the database needed.
    IF EXISTS (
        SELECT 1
        FROM pg_catalog.pg_auth_members m
        JOIN pg_catalog.pg_roles owner_role ON owner_role.oid = m.roleid
        JOIN pg_catalog.pg_roles admin_role ON admin_role.oid = m.member AND admin_role.oid = m.grantor
        WHERE owner_role.rolname = owner_name AND admin_role.rolname = current_user
    ) THEN
        EXECUTE format('REVOKE %I FROM CURRENT_USER GRANTED BY CURRENT_USER', owner_name);
    END IF;
END;
$disable$;
