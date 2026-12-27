// What a film or episode in the library has to be: HEVC video, and no more than 5.1 sound. What
// already is stays untouched; HEVC video and other sound tracks are copied, never encoded again.
const details = () => ({
  id: 'Tdarr_Plugin_home_hevc_surround',
  Stage: 'Pre-processing',
  Name: 'HEVC video, at most 5.1 sound',
  Type: 'Video',
  Operation: 'Transcode',
  Description: 'Converts other video to x265 and 7.1 sound to 5.1 Dolby Digital Plus. Keeps the rest.',
  Version: '1.00',
  Tags: 'ffmpeg,h265',
  Inputs: [],
});

// eslint-disable-next-line no-unused-vars
const plugin = (file, librarySettings, inputs, otherArguments) => {
  const response = {
    processFile: false,
    preset: '',
    container: '.mkv',
    handBrakeMode: false,
    FFmpegMode: true,
    reQueueAfter: false,
    infoLog: '',
  };
  const streams = (file.ffProbeData && file.ffProbeData.streams) || [];
  // Cover pictures count as video to ffprobe. They are left out of a converted file.
  const picture = (s) => (s.disposition && s.disposition.attached_pic === 1) || ['mjpeg', 'png'].includes(s.codec_name);
  const video = streams.filter((s) => s.codec_type === 'video' && !picture(s));
  if (video.length !== 1) {
    response.infoLog += `Left alone: ${video.length} video tracks.\n`;
    return response;
  }
  const encode = video[0].codec_name !== 'hevc';
  const surround = streams.filter((s) => s.codec_type === 'audio').some((s) => s.channels > 6);
  if (!encode && !surround) {
    response.infoLog += 'Already HEVC with at most 5.1 sound.\n';
    return response;
  }

  const args = [];
  const count = { video: 0, audio: 0, subtitle: 0, attachment: 0 };
  streams.forEach((s) => {
    // Data tracks (timecodes in MP4) cannot go into MKV.
    if (!(s.codec_type in count) || picture(s)) return;
    const n = count[s.codec_type];
    count[s.codec_type] += 1;
    args.push(`-map 0:${s.index}`);
    if (s.codec_type === 'video') {
      if (!encode) {
        args.push('-c:v copy');
        return;
      }
      args.push('-c:v libx265 -preset medium -crf 20 -pix_fmt yuv420p10le');
      ['color_primaries', 'color_transfer', 'color_space'].forEach((key) => {
        const flag = { color_primaries: '-color_primaries', color_transfer: '-color_trc', color_space: '-colorspace' }[key];
        if (s[key] && s[key] !== 'unknown') args.push(`${flag} ${s[key]}`);
      });
    } else if (s.codec_type === 'audio') {
      args.push(s.channels > 6 ? `-c:a:${n} eac3 -ac:a:${n} 6 -b:a:${n} 640k` : `-c:a:${n} copy`);
    } else if (s.codec_type === 'subtitle') {
      // MP4's own text subtitles cannot go into MKV as they are.
      args.push(s.codec_name === 'mov_text' ? `-c:s:${n} srt` : `-c:s:${n} copy`);
    }
  });
  if (count.attachment) args.push('-c:t copy');

  response.processFile = true;
  response.preset = `<io>${args.join(' ')} -max_muxing_queue_size 4096`;
  response.infoLog += `${encode ? `Converting ${video[0].codec_name} to x265. ` : ''}${surround ? 'Converting 7.1 sound to 5.1.' : ''}\n`;
  return response;
};

module.exports.details = details;
module.exports.plugin = plugin;
