# Pioneer DJ's effects: what earshot's presets are based on

Earshot's factory effects (`engine/src/fx/presets/`) are best guesses at Pioneer DJ's
Beat FX, Sound Color FX and Release FX, from the manuals below. The manuals describe
what each effect does and what its controls set. They don't describe the actual
signal processing, so the details (filter slopes, feedback curves, how far each knob
goes) are earshot's own and are tuned by ear.

"Q:" marks a quote from a manual.

Sources: DJM-750MK2 (pp.14–15), DJM-900NXS2 (Dutch edition, pp.17–19), DJM-A9
(pp.38–56), DJM-V10-LF (pp.43–64), DJM-S11 (pp.55–61), DJM-450, DDJ-FLX10
(pp.80–101), XDJ-RX3 (pp.83–108), XDJ-AZ (pp.117–127), rekordbox 7.2.8 (pp.176–184).

## Beat FX

The controls are the same on every mixer: BEAT ◄/► (a fraction of a beat), TIME (ms),
LEVEL/DEPTH, and an X-PAD on the mixers that have one. Q: "Turn the knob all the way
counterclockwise to output the original sound." (XDJ-AZ)

| Effect | What it does | BEAT | LEVEL/DEPTH | Tail after off |
|---|---|---|---|---|
| Delay | Q: "A delayed sound is output once" | 1/16–16 | Balance between original and delay | rings on |
| Echo | Q: "output several times and gradually attenuated" | 1/16–16 | Balance (DJM-S11: Q: "balance … and feedback") | rings on |
| Ping Pong | Q: "different delay times for the left and right … stereo-like" | 1/16–16 | Balance | rings on |
| Spiral | Reverb-like repeats; Q: "When the delay time is changed, the pitch changes simultaneously" | 1/16–16 | Q: "Sets feedback, and the balance" | rings on |
| Reverb | Reverberation; BEAT sets its extent, 1–100 % | 1–100 % | Balance (X-PAD: filter cutoff) | rings on |
| Shimmer (V10) | Q: "sparkling reverberation" (guessed to be reverb with an octave-up part) | 1–100 % | Balance | rings on |
| Helix | Records the input and repeats it; changing the time re-pitches what was recorded | 1/16–16 | Q: "Ratio of sound overlay"; fully clockwise freezes it | cuts |
| Trans | Q: "The sound is cut according to the beat fraction" | 1/16–16 | Q: "Sets the duty ratio and balance" | cuts |
| Filter | Q: "Changes the cut-off frequency cyclically" | 1/16–64 | Effect level; fully left is dry | cuts |
| Flanger | Q: "A 1-cycle flanger effect" | 1/16–64 | Q: "the more the effect is stressed" | cuts |
| Phaser | Q: "a cyclic phaser effect" | 1/16–64 | Effect level | cuts |
| Pitch | Q: "Changes the pitch of the source sound", −50 % to +100 % | — | The pitch; fully left is dry | cuts |
| Roll | Records the input at the press and repeats it | 1/16–16 | Balance | cuts |
| Slip Roll | Roll that records again whenever the length changes | 1/16–16 | Balance | cuts |
| Vinyl Brake | Slows to a stop over the beat fraction | 1/16–16 | The playback speed; fully left is normal speed | cuts |
| Mobius | An oscillator rising (or falling) forever in time with the beat, mixed over the input | ±1/16–64 | The oscillator's volume | cuts |
| Low Cut Echo (FLX10) | Echo with the lows cut from the repeats | 1/16–16 | Balance | rings on |
| Multi Tap Delay (FLX10) | Q: "delay sound up to 7 times in 1/8 beat units" | 1/16–16 | Balance | rings on |
| Enigma Jet (FLX10) | A flanger whose pitch keeps rising (positive beats) or falling | ±1/16–64 | How the effect applies | cuts |
| Back Spin (S11) | Q: "fast reversing the input sound" | 1/16–64 | Balance and spin speed | cuts |
| Kill (S11) | Fades the input to silence | — | Fully clockwise mutes | cuts |

### What the LEVEL/DEPTH knob does

1. **A balance of original and effect:** Delay, Echo, Ping Pong, Reverb, Shimmer,
   Roll, Low Cut Echo, Multi Tap Delay.
2. **A balance plus a second setting:** Spiral (feedback), Trans (duty), the DJM-S11's
   Echo (feedback).
3. **How strong the effect is (fully left is dry):** Flanger, Phaser, Filter, Enigma
   Jet.
4. **The effect's setting itself:** Pitch (how far), Vinyl Brake (speed), Helix
   (overlay, then freeze).
5. **The level of a generated sound added on top:** Mobius.

No manual says whether the output rises above the dry level, or whether the
original is cut at the top of the knob. rekordbox says Q: "The sound with the effect
is output when the knob is turned fully clockwise", which could mean either. Earshot
lets each effect choose: its knob can drive the dry level, the wet level, the output
(up to +12 dB) and any setting, separately.

## Sound Color FX

A single knob per channel, off at the centre, plus one PARAMETER knob shared by all
channels.

| Effect | Left | Right | PARAMETER |
|---|---|---|---|
| Space | Reverb on the lows and mids | Reverb on the mids and highs | Feedback |
| Dub Echo | Echo on the mids only | Echo on the highs only | Feedback |
| Sweep | Gate: tighter, less body (A9: a widening notch) | Band-pass, narrowing | Centre frequency |
| Noise | White noise through a filter whose cutoff comes down | … whose cutoff goes up | Noise volume |
| Crush | More distortion | Crushed sound through a high-pass | Amount |
| Filter | Low-pass cutoff comes down | High-pass cutoff goes up | Resonance |

## Release FX

From the XDJ-RX3 manual: V.Brake (short or long), B.Spin (short or long), Echo Out
(Q: "playing a 1-Beat Loop and fading out the sound"), Build Up, Mute, Ducking. In
rekordbox, Q: "Release FX is a function to apply effects, to cancel BEAT FX".
