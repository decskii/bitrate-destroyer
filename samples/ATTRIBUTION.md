# Sample Audio Attribution

All files in this directory are derived from the same recording and distributed under **CC BY-SA 4.0**:

- **Composition:** Antonio Vivaldi — *The Four Seasons, Concerto No. 1 in E major, Op. 8, RV 269, "Spring" (La Primavera), I. Allegro* (public domain composition, 1725)
- **Performance:** John Harrison (violin) with the Wichita State University Chamber Players, conducted by Robert Turizziani (recorded February 6, 2000)
- **Source:** [Wikimedia Commons — `File:Vivaldi - Four Seasons 1 Spring mvt 1 Allegro - John Harrison violin.oga`](https://commons.wikimedia.org/wiki/File:Vivaldi_-_Four_Seasons_1_Spring_mvt_1_Allegro_-_John_Harrison_violin.oga)
- **License:** [Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0)](https://creativecommons.org/licenses/by-sa/4.0/)

## Modifications

| File | Command / Preset | Details |
| :--- | :--- | :--- |
| `vivaldi_four_seasons_dvla_dwp_8kbps.mp3` | `bitrate_destroyer.py --preset dvla-dwp` | Full `3:35` movement, `8 kHz` mono, `380–2,950 Hz` PSTN bandpass, `12:1` AGC, hiss & `150 Hz` hum, `+6 dB` overdrive, 6-bit crush, `pcm_alaw` → 2-bit `g726` → `4.75k amr_nb` → `8k` MP3 |
| `vivaldi_four_seasons_nuclear_8kbps.mp3` | `bitrate_destroyer.py --preset nuclear --loop-seconds 30` | First 30 s, `420–2,650 Hz`, `+9 dB` overdrive, 5-bit crush, `pcm_alaw` → 2-bit `g726` → `libgsm` → `4.75k amr_nb` → `8k` MP3 |
| `vivaldi_four_seasons_nokia_3310_16kbps.mp3` | `bitrate_destroyer.py --preset nokia-3310 --loop-seconds 30` | First 30 s, `350–3,200 Hz`, `10:1` AGC, `pcm_alaw` → `libgsm` → `16k` MP3 |
| `vivaldi_four_seasons_office_pbx_24kbps.mp3` | `bitrate_destroyer.py --preset office-pbx --loop-seconds 30` | First 30 s, `300–3,400 Hz`, `6:1` AGC, `pcm_alaw` → 3-bit `g726` → `24k` MP3 |
