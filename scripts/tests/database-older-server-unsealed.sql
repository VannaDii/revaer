-- An older server must be left with no baseline and no Revaer schema.
DO $unsealed$
BEGIN
    IF to_regclass('revaer_system.database_baseline') IS NOT NULL
       OR EXISTS (SELECT 1 FROM pg_namespace WHERE nspname LIKE 'revaer\_%') THEN
        RAISE EXCEPTION 'an older server kept part of the refused schema';
    END IF;
END;
$unsealed$;
