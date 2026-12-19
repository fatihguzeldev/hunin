CREATE TRIGGER interrupt_submission AFTER INSERT ON control_owners
BEGIN
    SELECT sum(n) FROM (
        WITH RECURSIVE delay(n) AS (
            VALUES (1)
            UNION ALL
            SELECT n + 1 FROM delay WHERE n < 100000000
        )
        SELECT n FROM delay
    );
    SELECT RAISE(ABORT, 'worker was not killed');
END;
