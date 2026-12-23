"""The sound in the drawn screens. It is drawn, not measured: the brief gives numbers, not recordings.

It agrees with the numbers there are: a pause of 2.5 s in the podcast at 6.30-8.80 s, cut at 6.55-8.55 so that 0.5 s is left;
16.0 s in, 14.0 s out; the peaks of host, guest and music; music 6.3 dB down while someone speaks. Who speaks when is made up.
"""
import math

CUT = (6.55, 8.55)
TALK = {"host": [(0.3, 3.4), (8.8, 11.9)], "guest": [(3.7, 6.3), (12.2, 15.6)]}      # seconds of the recording
PEAK = {"host": 10 ** (-6.0 / 20), "guest": 10 ** (-6.9 / 20), "music": 10 ** (-12.7 / 20)}
DUCK = 10 ** (-6.3 / 20)


def noise(i, seed):
    v = math.sin(i * 12.9898 + seed * 78.233) * 43758.5453
    return v - math.floor(v)


def smooth(t, rate, seed):
    x = t * rate
    i = math.floor(x)
    f = x - i
    f = f * f * (3 - 2 * f)
    return noise(i, seed) * (1 - f) + noise(i + 1, seed) * f


def source_time(t):
    """The second of the recording that is heard at second t of the mix."""
    return t if t < CUT[0] else t + CUT[1] - CUT[0]


def talking(t):
    return next((k for k, v in TALK.items() for a, b in v if a <= t < b), None)


def bed(t, peak):
    beat = (t * 1.75) % 1
    return peak * (0.72 + 0.28 * (1 - beat) ** 2) * (0.9 + 0.1 * smooth(t, 3, 9))


def words(t, a, b, peak, seed):
    return peak * min(1, (t - a) / .12, (b - t) / .18) * (0.25 + 0.75 * smooth(t, 4.3, seed))


def level(track, t, ducked=True):
    """The peak level of a track of the podcast, 0 to 1, at a second of the recording."""
    if track == "music":
        return bed(t, PEAK["music"]) * (DUCK if ducked and any(talking(t + d) for d in (-.1, 0, .1)) else 1)
    if talking(t) != track:
        return 0.0
    a, b = next((a, b) for a, b in TALK[track] if a <= t < b)
    return words(t, a, b, PEAK[track], 3 if track == "host" else 5)


def columns(f, t0, t1, n):
    """The highest value of f in each of n columns between t0 and t1."""
    return [max(f(t0 + (t1 - t0) * (i + (k + .5) / 8) / n) for k in range(8)) for i in range(n)]


def peaks(track, t0, t1, n, ducked=True, mix_time=True):
    return columns(lambda t: level(track, source_time(t) if mix_time else t, ducked), t0, t1, n)
