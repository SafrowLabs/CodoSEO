-- CodoSEObot keeps to robots.txt on every request, and only goes out as itself: the hosted
-- service no longer lets a verified owner skip robots.txt, nor sends a browser's or a search
-- engine's name. Saved choices move to the nearest that remains: the phone-like ones to
-- CodoSEObot on a phone, every other to CodoSEObot. The
-- ignore_robots column stays, always false, so a rollback reads a valid row.
UPDATE site_access SET ignore_robots = false WHERE ignore_robots;
UPDATE site_access SET user_agent = 'codoseobot_mobile'
  WHERE user_agent IN ('chrome_mobile', 'googlebot_smartphone');
UPDATE site_access SET user_agent = 'codoseobot'
  WHERE user_agent IN ('chrome_desktop', 'googlebot', 'bingbot');
