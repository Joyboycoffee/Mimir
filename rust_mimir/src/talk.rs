//! Small talk without a chat model: "good morning", "thanks, man", "how are you", a joke, "what did you say?". Up to
//! 24 Dec each of these cost one of the chat model's few requests a day and a second or two of waiting.
//!
//! A request is small talk only when phrases from the lists below cover every word of it, so "how are you going to do
//! that" and "thank you for the music" stay with the chat model. So does anything that says how the user is (feel.rs).

use crate::basics;
use crate::feel::{self, Feeling};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What was said, from the least to the most telling: "okay, thanks, bye" is a bye.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Okay,
    Yes,
    No,
    /// "Wow", "really?"
    Wow,
    Good,
    /// "I'm fine"
    Fine,
    Ready,
    Oops,
    Hello,
    Afternoon,
    Evening,
    Morning,
    Thanks,
    Sorry,
    Praise,
    Love,
    Hearing,
    Back,
    Away,
    Bye,
    Bed,
    WhatNow,
    WhatsUp,
    HowAreYou,
    Life,
    NewYear,
    Christmas,
    Festival,
    Birthday,
    MyBirthday,
    Wait,
    Nothing,
    /// "What?", "say it again"
    Again,
    /// "Another one", which is about the joke before
    Another,
    Joke,
    Name,
    WhoAmI,
    Age,
    Maker,
    Real,
    WhoAreYou,
    /// "Are you the god of war?"
    NotAGod,
    Kratos,
    Story,
    Body,
    Abilities,
    Introduce,
    Unlock,
    FindPhone,
    Quiet,
    /// Only a piece of a sentence came through: "and then the ..."
    Fragment,
}

use Kind::*;

/// Lowercase, without apostrophes, in the short form: "I am" is "im", "gonna" is "going to".
const PHRASES: &[(Kind, &[&str])] = &[
    (Okay, &[
        "okay", "ok", "alright", "all right", "sure", "fine", "got it", "i see", "understood", "as you wish", "whatever", "right", "of course", "absolutely", "makes sense",
        "i got it", "ठीक है", "ठीक", "ओके", "theek hai", "thik hai",
    ]),
    (Yes, &["yes", "yeah", "yep", "yup", "yea", "aye", "correct", "exactly", "indeed", "true", "thats right", "thats true", "thats correct", "हां", "जी हां", "haan", "ji haan"]),
    (No, &["no", "nope", "nah", "not really", "नहीं", "nahi", "nahin"]),
    (Wow, &["wow", "oh my god", "omg", "oh my gosh", "whoa", "woah", "no way", "really", "seriously", "damn", "oh my", "वाह", "waah", "wah"]),
    (Good, &[
        "good", "very good", "nice", "very nice", "great", "perfect", "cool", "awesome", "amazing", "excellent", "brilliant", "fantastic", "wonderful", "lovely",
        "beautiful", "superb", "sweet", "good thing", "nice one", "good one", "thats good", "thats great", "thats nice", "thats cool", "thats awesome", "thats amazing",
        "thats perfect", "thats all right", "thats alright", "thats fine", "thats okay", "thats ok", "thats brilliant", "its okay", "its ok", "its fine", "its alright",
        "its all right", "its good", "no worries", "no problem", "fair enough", "sounds good", "works for me", "so good", "so cool", "so nice", "i love it", "love it",
        "i like it", "i like that", "it works", "it worked", "its working", "that worked", "that works", "you too", "same to you", "that was good", "that was great",
        "that was nice", "that was awesome", "that was cool", "अच्छा", "बढिया", "मस्त", "सही है", "badhiya", "mast", "accha", "acha",
    ]),
    (Fine, &[
        "im fine", "im good too", "im okay", "im ok", "im alright", "im great", "im doing good", "im doing great", "im doing fine", "im doing well", "im well", "doing good",
        "doing fine", "doing great", "all good", "not bad", "im good too", "im fine too", "im also good", "im also fine", "मैं ठीक हूं", "main theek hoon", "main thik hu",
    ]),
    (Ready, &[
        "here we go", "lets go", "im ready", "im ready to go", "we are ready", "we are ready to go", "were ready", "were ready to go", "lets do it", "lets do this", "lets start", "lets begin",
        "lets get started", "चलो", "chalo",
    ]),
    (Oops, &["oops", "whoops", "oh no", "oh boy", "uh oh", "oh crap", "crap", "oh shit", "shit"]),
    (Hello, &[
        "hello", "hi", "hey", "howdy", "hiya", "heya", "yo", "hello there", "hi there", "hey there", "hey you", "greetings", "mimir", "hey mimir", "hi mimir", "hello mimir",
        // his name, as speech-to-text writes it
        "hemimir", "hey me", "hey memir", "amen",
        "नमस्ते", "नमस्कार", "हेलो", "हैलो", "हाय", "namaste", "namaskar",
    ]),
    (Morning, &["good morning", "morning", "a very good morning", "very good morning", "good morning to you", "सुप्रभात", "गुड मॉर्निंग", "shubh prabhat"]),
    (Afternoon, &["good afternoon", "afternoon", "गुड आफ्टरनून"]),
    (Evening, &["good evening", "evening", "गुड इवनिंग", "शुभ संध्या"]),
    (Thanks, &[
        "thank you", "thanks", "thank you so much", "thank you very much", "thanks a lot", "thanks so much", "thanks very much", "thanks a million", "many thanks",
        "thanks a bunch", "cheers", "appreciate it", "i appreciate it", "i appreciate that", "much appreciated", "thank you for that", "thanks for that", "thanks for the help",
        "thanks for your help", "thank you for your help", "thank you for the help", "thanks for helping", "thanks for helping me", "thank you for helping me", "thx",
        "धन्यवाद", "शुक्रिया", "थैंक यू", "थैंक्यू", "थैंक्स", "बहुत धन्यवाद", "बहुत शुक्रिया", "बहुत बहुत धन्यवाद", "बहुत बहुत शुक्रिया", "dhanyavad", "dhanyawad", "shukriya",
        "bahut shukriya", "bahut bahut shukriya", "bahut dhanyavad",
    ]),
    (Sorry, &[
        "sorry", "im sorry", "my bad", "so sorry", "im so sorry", "im really sorry", "i apologize", "i apologise", "apologies", "my apologies", "my mistake", "sorry about that",
        "sorry for that", "i didnt mean it", "i didnt mean that", "i was joking", "i was kidding", "kidding", "im kidding", "joking", "im joking", "only joking", "माफ करना",
        "सॉरी", "maaf karna",
    ]),
    (Praise, &[
        "good job", "great job", "nice job", "well done", "good work", "nice work", "great work", "good boy", "youre awesome", "youre so awesome", "youre great", "youre amazing",
        "youre so amazing", "youre the best", "youre so good", "youre very good", "youre good", "youre cool", "youre so cool", "youre brilliant", "youre a genius", "youre smart",
        "youre so smart", "youre very smart", "youre funny", "youre so funny", "youre very funny", "youre hilarious", "that was funny", "thats funny", "that was hilarious",
        "thats hilarious", "youre a legend", "you rock", "you did it", "you did good", "you did great", "you did well", "youre doing great", "youre doing good", "youre perfect",
        "youre goated", "youre the goat", "youre a goat",
        "i like your voice", "you sound good", "you sound great", "nice voice", "im proud of you", "proud of you", "thats my boy", "शाबाश", "बहुत बढिया", "बहुत अच्छे",
        "बहुत खूब", "shabash", "bahut badhiya",
    ]),
    (Love, &[
        "i love you", "love you", "i love you too", "love you too", "i love you so much", "i love you man", "do you love me", "do you like me", "i like you", "i really like you",
        "i missed you", "i miss you", "did you miss me", "do you miss me",
    ]),
    (Hearing, &[
        "are you there", "are you here", "you there", "can you hear me", "do you hear me", "you hear me", "are you listening", "are you listening to me", "are you awake",
        "you awake", "are you up", "are you on", "are you online", "are you working", "are you alive", "are you with me", "are you still there", "anyone there", "anybody there",
        "anybody home", "testing", "test", "mic check", "mic test", "mike check", "microphone check", "microphone test", "one two three", "1 2 3", "one two", "1 2", "check check",
        "sound check", "is this thing on", "सुन रहे हो", "क्या तुम सुन रहे हो", "sun rahe ho",
    ]),
    (Back, &[
        "im back", "im home", "im back home", "we are back", "we are home", "were back", "were home", "guess whos back", "im here", "im back again", "i came back", "मैं आ गया", "main aa gaya",
    ]),
    (Away, &[
        "im leaving", "im going out", "im heading out", "im off", "i have to go", "i got to go", "got to go", "ive got to go", "i need to go", "im going to go", "im going",
        "going to have to go", "im going to have to go", "i should go", "i must go", "im going to leave", "im going outside", "going out", "heading out", "brb", "be right back",
        "ill be right back", "ill be back", "ill be back soon", "ill be back in a minute", "ill be back in a bit", "back in a minute", "back in a bit", "im going to eat",
        "im going to eat something", "im going to take a shower", "going to take a shower", "im going for a walk", "ill go", "i go",
    ]),
    (Bye, &[
        "bye", "bye bye", "goodbye", "good bye", "see you", "see you later", "see you soon", "see you tomorrow", "see you around", "see you again", "see you then",
        "ill see you later", "ill see you", "ill see you tomorrow", "ill see you soon", "ill see you around", "lets see you later", "see you on the next", "see you in the next one",
        "see you next time", "catch you later", "talk to you later", "ill talk to you later", "talk later", "later", "take care", "take care of yourself", "ciao", "peace out",
        "until next time", "have a nice day", "have a good day", "have a good one", "have a great day", "cya", "अलविदा", "बाय", "बाय बाय", "फिर मिलेंगे", "alvida", "phir milenge",
    ]),
    (Bed, &[
        "im going to sleep", "im going to bed", "going to bed", "going to sleep", "im off to bed", "time for bed", "time to sleep", "i should sleep", "im heading to bed",
        "im going to go to bed", "im going to go to sleep", "i have to sleep", "sweet dreams", "sleep well",
    ]),
    (WhatNow, &["what now", "now what", "whats next", "what next", "what else"]),
    (WhatsUp, &[
        "whats up", "sup", "wassup", "what are you doing", "what are you up to", "what you doing", "what you up to", "whats going on", "whats happening", "whats new",
        "anything new", "whats cooking", "what have you been up to", "what have you been doing", "whats up with you", "क्या कर रहे हो", "क्या चल रहा है", "और बताओ", "और सुनाओ",
        "kya kar rahe ho", "kya chal raha hai", "aur batao", "aur sunao",
    ]),
    (HowAreYou, &[
        "how are you", "how are you doing", "how are you feeling", "hows it going", "how are things", "how are things going", "how do you do", "how have you been", "hows everything",
        "how you doing", "how you been", "hows life", "how was life", "how was life these days", "hows life these days", "hows life treating you", "how goes it", "are you okay",
        "are you ok", "are you alright", "are you good", "are you fine", "are you well", "you okay", "you good", "you alright", "what about you", "how about you", "and you",
        "how are you these days", "hows it doing", "hows it going with you", "कैसे हो", "आप कैसे हो", "तुम कैसे हो", "आप कैसे हैं", "कैसे हैं आप", "कैसे हो आप", "कैसे हो तुम", "क्या हाल है", "क्या हाल चाल है", "क्या हाल चाल",
        "kaise ho", "aap kaise ho", "tum kaise ho", "kaise ho aap", "kaise ho tum", "aap kaise hain", "kaise hain aap", "kya haal hai", "kya hal hai", "kya haal chaal hai",
    ]),
    (Life, &[
        "how was your day", "hows your day", "hows your day going", "hows your day been", "how has your day been", "how was your night", "did you sleep well", "how did you sleep",
        "how was this morning", "how was your morning", "hows your morning", "how was your evening", "hows your evening", "how was your week", "hows your week",
    ]),
    (NewYear, &["happy new year", "happy new years"]),
    (Christmas, &["merry christmas", "happy christmas", "merry xmas", "merry christmas to you"]),
    (Festival, &[
        "happy diwali", "happy holi", "happy eid", "eid mubarak", "happy dussehra", "happy lohri", "happy raksha bandhan", "happy independence day", "happy republic day",
        "happy easter", "happy halloween", "happy holidays", "happy navratri", "happy ganesh chaturthi", "दिवाली मुबारक", "होली मुबारक", "ईद मुबारक",
    ]),
    (Birthday, &["happy birthday", "happy birthday to you", "happy birthday mimir"]),
    (MyBirthday, &["its my birthday", "is my birthday", "today is my birthday"]),
    (Wait, &[
        "wait", "hold on", "one second", "one sec", "a second", "one moment", "a moment", "one minute", "a minute", "give me a second", "give me a sec", "give me a minute",
        "give me a moment", "give me one second", "give me one minute", "wait a second", "wait a minute", "wait a sec", "wait a moment", "hang on", "hold on a second",
        "hold on a minute", "hold up", "रुको", "एक मिनट", "ruko", "ek minute",
    ]),
    (Nothing, &[
        "nothing", "nothing much", "nothing else", "never mind", "nevermind", "forget it", "forget about it", "forget that", "leave it", "leave it be", "let it be", "let it go",
        "no thanks", "no thank you", "thats all", "thats it", "that will be all", "thatll be all", "im good", "im done", "i dont need anything", "dont worry",
        "dont worry about it", "dont mind me", "ignore that", "ignore me", "ignore it", "dismiss", "dismiss it", "i can dismiss it", "you can dismiss it", "close yourself",
        "hide yourself", "go away", "you can go", "you may go", "i wasnt talking to you", "i was not talking to you", "im not talking to you", "not you", "i didnt call you",
        "i didnt say anything", "कुछ नहीं", "रहने दो", "जाने दो", "kuch nahi", "rehne do", "jaane do",
    ]),
    (Again, &[
        "what", "what did you say", "what did you just say", "what did you say to me", "what was that", "pardon", "pardon me", "come again", "huh", "say again", "say that again",
        "say it again", "repeat", "repeat that", "repeat it", "can you repeat that", "can you repeat it", "can you repeat", "could you repeat that", "can you say that again",
        "can you say it again", "could you say that again", "once more", "one more time", "tell me again", "can you tell me again", "tell me that again", "i didnt hear you",
        "i didnt hear that", "i didnt catch that", "i didnt get that", "i didnt hear it", "i missed that", "excuse me", "tell me what you said", "tell me what you just said",
        "फिर से बोलो", "क्या बोला", "क्या कहा", "दोबारा बोलो", "phir se bolo", "kya bola", "kya kaha", "dobara bolo",
    ]),
    (Another, &["another one", "one more", "another", "tell me another one", "tell me another", "tell me one more", "एक और", "और एक", "ek aur"]),
    (Joke, &[
        "tell me a joke", "tell a joke", "tell me joke", "joke", "a joke", "say a joke", "say something funny", "tell me something funny", "make me laugh", "crack a joke",
        "do you know a joke", "do you know any jokes", "do you have a joke", "do you have any jokes", "got a joke", "got any jokes", "give me a joke", "i want to hear a joke",
        "can you tell me a joke", "can you tell a joke", "tell me one joke", "tell me another joke", "another joke", "one more joke", "entertain me", "tell me a funny joke",
        "tell me a good joke", "जोक सुनाओ", "एक जोक सुनाओ", "कोई जोक सुनाओ", "मुझे एक जोक सुनाओ", "मुझे कोई जोक सुनाओ", "चुटकुला सुनाओ", "एक चुटकुला सुनाओ", "कोई चुटकुला सुनाओ",
        "joke sunao", "ek joke sunao", "koi joke sunao",
    ]),
    (Name, &[
        "whats your name", "your name", "do you have a name", "what should i call you", "what do i call you", "tell me your name", "what are you called", "तुम्हारा नाम क्या है",
        "आपका नाम क्या है", "tumhara naam kya hai", "aapka naam kya hai",
    ]),
    (WhoAmI, &["who am i", "whats my name", "do you know my name", "do you know who im", "say my name", "do you remember me", "do you remember my name", "मेरा नाम क्या है", "mera naam kya hai"]),
    (Age, &["how old are you", "whats your age", "when were you born", "when were you made", "whens your birthday"]),
    (Maker, &[
        "who made you", "who created you", "who built you", "whos your creator", "whos your maker", "whos your owner", "whos your boss", "whos your master", "who programmed you",
        "who designed you", "who developed you", "who owns you", "तुम्हें किसने बनाया", "आपको किसने बनाया", "tumhe kisne banaya",
    ]),
    (Real, &["are you real", "are you human", "are you a human", "are you a robot", "are you an ai", "are you a machine", "are you a person", "are you a real person"]),
    (WhoAreYou, &[
        "who are you", "what are you", "tell me about yourself", "tell me something about yourself", "talk about yourself", "describe yourself", "whats mimir", "whos mimir",
        "tell me who youre", "तुम कौन हो", "आप कौन हो", "आप कौन हैं", "कौन हो तुम", "tum kaun ho", "aap kaun ho", "kaun ho tum",
    ]),
    // in English: takes_him_for_a_god
    (NotAGod, &["क्या तुम गॉड ऑफ वॉर हो", "तुम गॉड ऑफ वॉर हो", "क्या तुम भगवान हो", "kya tum god of war ho", "tum god of war ho", "kya tum bhagwan ho"]),
    (Kratos, &["whos kratos", "tell me about kratos", "do you know kratos", "do you know who kratos is", "whos the god of war", "whos the real god of war", "whos god of war"]),
    (Story, &[
        "where are you from", "where do you come from", "whats your story", "tell me your story", "tell me about your past", "what did you do before", "which game are you from",
        "what game are you from", "are you from a game", "are you from god of war", "are you from the game god of war", "are you the mimir from god of war", "are you mimir from god of war",
    ]),
    (Body, &[
        "wheres your body", "do you have a body", "dont you have a body", "what happened to your body", "how did you lose your body", "how did you lose your head", "who cut off your head",
        "who cut your head off", "why are you a head", "why are you just a head", "why are you only a head", "are you just a head", "are you only a head",
    ]),
    (Abilities, &[
        "what can you do", "what all can you do", "what can you do for me", "how can you help me", "how can you help", "what do you do", "what are your features",
        "what are you capable of", "what are your abilities", "what can i ask you", "what can i ask", "what can i say", "what else can you do", "what are you good at",
        "what are all the things you can do", "what things can you do", "तुम क्या कर सकते हो", "आप क्या कर सकते हो", "आप क्या कर सकते हैं", "tum kya kar sakte ho", "aap kya kar sakte ho",
    ]),
    (Introduce, &["introduce yourself", "अपना परिचय दो", "अपना परिचय दीजिए", "अपने बारे में बताओ", "apna parichay do", "apne baare mein batao"]),
    (Unlock, &[
        "unlock the pc", "unlock my pc", "unlock pc", "unlock the computer", "unlock my computer", "unlock the screen", "unlock windows", "unlock the system", "unlock this pc",
        "can you unlock the pc", "can you unlock my pc", "can you unlock the computer", "you can unlock the pc", "can you unlock it", "unlock it",
    ]),
    (FindPhone, &[
        "ring my phone", "find my phone", "wheres my phone", "where did i put my phone", "call my phone", "i cant find my phone", "ive lost my phone", "i lost my phone",
        "make my phone ring", "locate my phone", "can you find my phone", "can you ring my phone", "help me find my phone", "ping my phone", "buzz my phone", "where did i leave my phone",
    ]),
    (Quiet, &[
        "stop talking", "shut up", "be quiet", "quiet", "silence", "hush", "shush", "shh", "zip it", "stop speaking", "dont talk", "dont speak", "enough", "thats enough",
        "enough talking", "keep quiet", "stay quiet", "stay silent", "be silent", "you talk too much", "चुप", "चुप रहो", "चुप हो जाओ", "बस", "बस करो", "chup", "chup raho",
        "chup ho jao", "bas", "bas karo",
    ]),
];

/// Words around all of this that carry nothing.
const FILL: &[&str] = &[
    "man", "bro", "brother", "lad", "mate", "dude", "buddy", "sir", "boss", "my friend", "my man", "my dear", "dear", "friend", "mimir", "oh", "ah", "um", "uh", "er", "erm", "ehm",
    "uhm", "so", "well", "and", "then", "now", "just", "please", "there", "today", "right now", "again", "though", "anyway", "anyways", "also", "too", "here", "guys", "you know",
    "look", "i mean", "i guess", "i think", "haha", "hahaha", "lol", "for now", "for today", "exactly", "actually", "very much", "but", "like", "a bit", "all", "to you", "for me", "my boy",
    "भाई", "यार", "जी", "ना", "अरे", "दोस्त", "मिमिर", "bhai", "yaar", "na", "ji", "dost",
];

/// Words as `PHRASES` has them.
fn plain(text: &str) -> Vec<String> {
    let all = basics::words(text);
    let mut w: Vec<String> = Vec::new();
    for x in all {
        match x.as_str() {
            "gonna" => w.extend(["going".into(), "to".into()]),
            "gotta" => w.extend(["got".into(), "to".into()]),
            "wanna" => w.extend(["want".into(), "to".into()]),
            "ya" | "u" => w.push("you".into()),
            "whatre" => w.extend(["what".into(), "are".into()]),
            "cannot" => w.push("cant".into()),
            "cratos" | "kratus" | "cratus" => w.push("kratos".into()),
            _ => w.push(x),
        }
    }
    const SHORT: &[(&str, &str, &str)] = &[
        ("i", "am", "im"), ("you", "are", "youre"), ("that", "is", "thats"), ("it", "is", "its"), ("what", "is", "whats"), ("how", "is", "hows"), ("who", "is", "whos"),
        ("where", "is", "wheres"), ("when", "is", "whens"), ("i", "will", "ill"), ("i", "have", "ive"), ("do", "not", "dont"), ("did", "not", "didnt"), ("let", "us", "lets"),
        ("can", "not", "cant"),
    ];
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < w.len() {
        let short = w.get(i + 1).and_then(|b| SHORT.iter().find(|s| s.0 == w[i] && s.1 == b.as_str()));
        // "I have to go" stays as it is
        match short.filter(|s| s.2 != "ive" || w.get(i + 2).map(String::as_str) != Some("to")) {
            Some(s) => {
                out.push(s.2.into());
                i += 2;
            }
            None => {
                out.push(w[i].clone());
                i += 1;
            }
        }
    }
    out
}

fn is_hum(w: &str) -> bool {
    w.len() >= 2 && w.chars().all(|c| matches!(c, 'h' | 'm')) || w.len() >= 3 && w.starts_with("aa") && w.chars().all(|c| matches!(c, 'a' | 'h'))
}

/// The phrases that cover all of `w` from `i` on; the longest is tried first.
fn cover(w: &[String], i: usize, found: &mut Vec<Kind>) -> bool {
    if i == w.len() {
        return true;
    }
    let at = |p: &str| {
        let n = p.split(' ').count();
        (i + n <= w.len() && p.split(' ').zip(&w[i..]).all(|(a, b)| a == b)).then_some(n)
    };
    let mut ways: Vec<(usize, Option<Kind>)> = Vec::new();
    for (kind, list) in PHRASES {
        ways.extend(list.iter().filter_map(|p| at(p)).map(|n| (n, Some(*kind))));
    }
    ways.extend(FILL.iter().filter_map(|p| at(p)).map(|n| (n, None)));
    // somebody calls him: "Nothing, Alex, nothing."
    if is_hum(&w[i]) || w[i] == crate::personal::me().to_lowercase() {
        ways.push((1, None));
    }
    // of the same length, a phrase says more than a filler
    ways.sort_by_key(|(n, k)| (std::cmp::Reverse(*n), k.is_none()));
    ways.dedup();
    for (n, kind) in ways {
        found.extend(kind);
        if cover(w, i + n, found) {
            return true;
        }
        if kind.is_some() {
            found.pop();
        }
    }
    false
}

/// "Can you introduce yourself to my friend here, but in Hindi?": to whom does not matter.
fn introduces(w: &[String]) -> bool {
    const TO: &[&str] = &[
        "can", "could", "you", "please", "introduce", "yourself", "to", "my", "our", "the", "a", "friend", "friends", "mother", "mom", "mum", "mummy", "father", "dad", "papa",
        "sister", "brother", "brothers", "sisters", "family", "cousin", "cousins", "uncle", "aunt", "aunty", "wife", "girlfriend", "parents", "teacher", "guest", "guests", "everyone",
        "everybody", "them", "him", "her", "us", "all", "here", "in", "hindi", "but", "now", "okay", "ok", "just", "and", "again", "guys", "people", "english", "bro", "man", "lad",
    ];
    w.windows(2).any(|p| p[0] == "introduce" && p[1] == "yourself") && w.iter().all(|x| TO.contains(&x.as_str()) || is_hum(x) || x == "um" || x == "uh")
}

/// "Are you really the god of war?", "Why do you call yourself Kratos?"
fn takes_him_for_a_god(w: &[String]) -> bool {
    const AROUND: &[&str] = &[
        "are", "were", "you", "youre", "yourself", "is", "it", "that", "true", "really", "actually", "real", "the", "a", "god", "of", "war", "kratos", "or", "not", "but", "so", "why",
        "do", "did", "dont", "arent", "never", "stop", "who", "told", "call", "called", "calling", "say", "said", "saying", "just", "then", "i", "thought", "man", "bro", "brother", "lad", "mimir", "hey", "wait", "no", "okay", "ok",
        "oh", "well", "um", "uh",
    ];
    let has = |p: &[&str]| w.windows(p.len()).any(|x| x.iter().zip(p).all(|(a, b)| a == b));
    (has(&["god", "of", "war"]) || has(&["a", "god"]) || has(&["kratos"]))
        && w.iter().any(|x| matches!(x.as_str(), "you" | "youre" | "yourself"))
        && w.iter().all(|x| AROUND.contains(&x.as_str()) || is_hum(x))
}

/// "I'm going to the bathroom"
fn goes_somewhere(w: &[String]) -> bool {
    const PLACES: &[&str] = &[
        "bathroom", "toilet", "washroom", "restroom", "loo", "kitchen", "gym", "market", "shop", "store", "school", "college", "work", "office", "class", "temple", "shower",
    ];
    let w: Vec<&str> = w.iter().map(String::as_str).filter(|x| !matches!(*x, "okay" | "ok" | "so" | "now" | "just" | "well" | "oh" | "um" | "uh")).collect();
    let rest = match w[..] {
        ["im" | "i", "going" | "heading" | "off", "to", ref r @ ..] | ["going" | "heading", "to", ref r @ ..] => r,
        _ => return false,
    };
    let rest = if let ["go", "to", r @ ..] = rest { r } else { rest };
    let rest = if let ["the", r @ ..] = rest { r } else { rest };
    matches!(rest, [p] if PLACES.contains(p))
}

/// "Marla, how are you doing?", "Thanks, Nadia.": his name, as speech-to-text wrote it.
fn beside_a_name(text: &str) -> Option<Kind> {
    const NO_NAME: &[&str] = &[
        "not", "now", "music", "song", "light", "lights", "fan", "stop", "play", "pause", "next", "open", "close", "turn", "what", "who", "why", "how", "when", "where", "which",
        "are", "can", "does", "did", "will", "would", "should", "could", "the", "off", "tomorrow", "today", "tonight", "weather", "time", "timer", "hindi", "english", "for",
        "with", "from", "about", "and", "but", "his", "her", "she", "they", "you", "your", "one", "two", "all", "never", "don", "dont", "wait", "again",
    ];
    let (a, b) = text.split_once(',').filter(|(_, b)| !b.contains(','))?;
    let name = |s: &str| {
        let w = basics::words(s);
        (1..=2).contains(&w.len()) && w.iter().all(|x| x.chars().count() >= 3 && x.chars().all(char::is_alphabetic) && !NO_NAME.contains(&x.as_str()))
    };
    let greets = |s: &str| {
        kind(s).filter(|k| {
            matches!(k, Hello | HowAreYou | WhoAreYou | NotAGod | Name | Age | Joke | Hearing | WhatsUp | Abilities | Introduce | Thanks | Morning | Afternoon | Evening | Praise)
        })
    };
    [(a, b), (b, a)].into_iter().find_map(|(who, said)| greets(said).filter(|_| name(who)))
}

/// "Can you ...", "and then the the ...", "he's a little ...": it breaks off.
fn breaks_off(w: &[String]) -> bool {
    const SMALL: &[&str] = &[
        "and", "is", "me", "i", "im", "am", "can", "you", "like", "hes", "shes", "a", "an", "little", "then", "the", "so", "um", "uh", "ehm", "er", "but", "or", "to", "of", "it",
        "its", "if", "that", "thats", "this", "with", "for", "my", "are", "do", "does", "will", "would", "could", "please", "just", "in", "on", "at", "we", "he", "she", "they",
        "was", "were", "because", "what", "how", "which", "from", "about", "oh", "ah",
    ];
    const OPEN: &[&str] = &["and", "is", "the", "a", "an", "to", "of", "i", "im", "with", "for", "my", "or", "but", "so", "like", "if", "hes", "shes", "because", "from", "um", "uh", "ehm", "er", "oh", "ah"];
    let v: Vec<&str> = w.iter().map(String::as_str).collect();
    let last = v.last().copied().unwrap_or("");
    if matches!(v[..], ["do" | "did", "you", "know"] | ["tell", "me"] | ["can", "you", "tell", "me"]) {
        return true;
    }
    let open = OPEN.contains(&last) || v == ["me"] || v == ["you"] || matches!(v[..], [.., "can" | "could" | "will" | "would", "you"] | [.., "a", "little"]);
    !v.is_empty() && v.len() <= 6 && open && v.iter().all(|x| SMALL.contains(x) || is_hum(x))
}

/// "I ask that", "please", "can you tell me?": only words around a question.
pub fn says_nothing(text: &str) -> bool {
    const AROUND: &[&str] = &[
        "tell me", "i ask that", "i asked that", "i asked", "i asked you", "i am asking", "im asking", "im asking you", "answer me", "answer that", "let me know",
        "i want to know", "do you know", "if you can", "you know", "i wonder", "i was wondering", "tell me that", "tell me please", "say it", "say that",
    ];
    let w = plain(&basics::core(text).join(" "));
    let mut found = Vec::new();
    w.is_empty() || AROUND.contains(&w.join(" ").as_str()) || cover(&w, 0, &mut found) && found.is_empty()
}

/// Said back to a greeting that comes with a command or a question: "How are you? Turn off the light."
pub fn in_passing(kind: Kind) -> Option<&'static str> {
    Some(match kind {
        Morning => "Morning!",
        Afternoon => "Afternoon!",
        Evening => "Evening!",
        HowAreYou => "Never better.",
        WhatsUp => "Not much.",
        Life => "Quiet, but good.",
        _ => return None,
    })
}

/// "Are you there?", "how is it going?": no question to be answered before anything else is done.
pub fn is_greeting(text: &str) -> bool {
    kind(text).is_some_and(|k| matches!(k, Hello | Hearing) || in_passing(k).is_some())
}

/// Beside a question it needs no answer.
pub fn needs_nothing(kind: Kind) -> bool {
    matches!(kind, Okay | Yes | No | Wow | Good | Fine | Ready | Hello | Thanks | Sorry | Praise | Hearing)
}

/// What small talk `text` is; None when any word of it is about something else.
pub fn kind(text: &str) -> Option<Kind> {
    let w = plain(text);
    if w.is_empty() || w.len() > 24 {
        return None;
    }
    if introduces(&w) {
        return Some(Introduce);
    }
    if takes_him_for_a_god(&w) {
        return Some(NotAGod);
    }
    if goes_somewhere(&w) {
        return Some(Away);
    }
    // "can you tell me who you are?"
    let asked = match w.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["can" | "could" | "would" | "will", "you", "please", _, ..] => 3,
        ["can" | "could" | "would" | "will", "you", _, ..] => 2,
        _ => 0,
    };
    for from in [0, asked] {
        let mut found = Vec::new();
        if cover(&w, from, &mut found) {
            if let Some(k) = found.iter().max() {
                return Some(*k);
            }
        }
    }
    // only "hmm"
    if w.iter().all(|x| is_hum(x)) {
        return Some(Nothing);
    }
    // "I'm going to go" ends in no open word, "I'm going to" does
    beside_a_name(text).or_else(|| breaks_off(&w).then_some(Fragment))
}

/// What is around the words.
#[derive(Default)]
pub struct Around {
    /// Hour of the day, and the time as it is said
    pub hour: u32,
    pub clock: String,
    /// "It's sunny and 12 degrees outside, lad."
    pub weather: Option<String>,
    /// What Mimir said last, unless that was long ago
    pub last_reply: Option<String>,
    /// That was a moment ago, and a question
    pub asked: bool,
    /// That was a moment ago, and from the chat model
    pub in_talk: bool,
    pub feeling: Option<Feeling>,
    /// The talk is a hard one (feel.rs)
    pub hard: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub kind: Kind,
    pub say: String,
    /// Only shown in the pill
    pub quiet: bool,
}

/// The answer, or None when this is for the chat model after all.
pub fn answer(text: &str, around: &Around) -> Option<Reply> {
    let kind = kind(text)?;
    let fits = match around.feeling {
        _ if around.hard => false,
        None => true,
        Some(Feeling::Fond) => true,
        Some(Feeling::Glad) => matches!(kind, MyBirthday),
        Some(Feeling::Cross | Feeling::Enough) => matches!(kind, Quiet | Nothing),
        Some(_) => false,
    };
    if !fits {
        return None;
    }
    let say = |s: String| Some(Reply { kind, say: s, quiet: false });
    let show = |s: &str| Some(Reply { kind, say: s.into(), quiet: true });
    if around.asked && matches!(kind, No | Nothing) {
        return say("Alright, lad.".into());
    }
    // asked once more, and again only a piece: that is enough
    if around.asked && kind == Fragment {
        return show("Didn't catch that");
    }
    // "yes", "sure", "really?" are about what was said before them
    if around.asked && matches!(kind, Okay | Yes | Good | Fine | Wow | Ready | Oops | Another) || around.in_talk && matches!(kind, Yes | No | Wow) {
        return None;
    }
    if in_hindi(text) {
        if let Some(lines) = in_hindi_lines(kind) {
            return say(pick(lines));
        }
    }
    let me = crate::personal::me();
    match kind {
        Okay | Nothing => show("Okay"),
        No => show("Okay"),
        Quiet => show("Quiet"),
        Wait => show("Waiting"),
        Again => match &around.last_reply {
            Some(last) if last.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c)) => say(last.clone()),
            Some(last) => say(format!("I said: {}", last)),
            None => say("I didn't say anything, lad.".into()),
        },
        Another => {
            // the lock is let go before the next joke takes it
            let fresh = JOKED.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at.elapsed() < Duration::from_secs(180));
            fresh.then(|| Reply { kind: Joke, say: joke(), quiet: false })
        }
        Joke => say(joke()),
        Love => say(feel::answer(Feeling::Fond, text)),
        Morning | Afternoon | Evening => {
            let (name, right) = match kind {
                Morning => ("Morning", (4..12).contains(&around.hour)),
                Afternoon => ("Afternoon", (12..18).contains(&around.hour)),
                _ => ("Evening", (16..24).contains(&around.hour)),
            };
            if !right {
                return say(format!("{}? It's {}, lad.", name, around.clock));
            }
            let mut s = pick(lines(kind));
            // once a day is news enough
            static TOLD: Mutex<Option<Instant>> = Mutex::new(None);
            let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
            if let (Morning, Some(w), true) = (kind, &around.weather, told.map_or(true, |t| t.elapsed() > Duration::from_secs(6 * 3600))) {
                *told = Some(Instant::now());
                s = format!("{} {}", s, w);
            }
            say(s)
        }
        WhoAmI => say(format!("You're {}, lad. I'd know that voice anywhere.", me)),
        Maker => say(format!("{} built me, lad, right here on this PC. Blame nobody else.", me)),
        Introduce => say(format!(
            "Hello there. I'm Mimir, the smartest man alive. I used to advise gods. Now I live in this PC, run the lights and the music, and try to keep {} out of trouble. Pleased to meet you.",
            me
        )),
        _ => say(pick(lines(kind))),
    }
}

fn in_hindi(text: &str) -> bool {
    const LATIN: &[&str] = &[
        "kaise", "kya", "haal", "hai", "ho", "shukriya", "dhanyavad", "dhanyawad", "namaste", "namaskar", "sunao", "kaun", "naam", "batao", "theek", "thik", "alvida", "milenge", "parichay",
        "hindi",
    ];
    text.chars().any(|c| ('\u{900}'..='\u{97f}').contains(&c)) || basics::words(text).iter().any(|w| LATIN.contains(&w.as_str()))
}

fn in_hindi_lines(kind: Kind) -> Option<&'static [&'static str]> {
    Some(match kind {
        Hello => &["नमस्ते भाई, बोलो, क्या करूँ?", "हाँ भाई, सुन रहा हूँ। क्या चाहिए?"],
        Morning => &["सुप्रभात भाई। चलो, आज का दिन अच्छा बनाते हैं।"],
        Afternoon | Evening => &["नमस्ते भाई।"],
        HowAreYou | Life => &["मैं बढ़िया हूँ भाई, आपके कंप्यूटर में मज़े से रह रहा हूँ।", "एकदम मस्त, भाई।"],
        WhatsUp => &["बस, आपके कंप्यूटर और लाइट का ध्यान रख रहा हूँ।", "कुछ ख़ास नहीं भाई, आपके हुक्म का इंतज़ार कर रहा हूँ।"],
        Thanks => &["अरे, कोई बात नहीं भाई।", "हमेशा, भाई।"],
        Sorry => &["कोई बात नहीं भाई।"],
        Praise | Good => &["शुक्रिया भाई।"],
        Bye | Away => &["फिर मिलेंगे भाई।", "ठीक है भाई, मैं यहीं हूँ।"],
        Back => &["आ गए भाई, स्वागत है।"],
        Hearing => &["हाँ भाई, सुन रहा हूँ।"],
        Name => &["मेरा नाम मिमिर है, भाई।"],
        NotAGod => &["नहीं भाई, गॉड ऑफ़ वॉर तो क्रेटोस है। मैं तो बस दुनिया का सबसे होशियार इंसान हूँ।"],
        WhoAreYou | Introduce => &["नमस्ते! मैं मिमिर हूँ, दुनिया का सबसे होशियार इंसान। मैं इसी कंप्यूटर में रहता हूँ, और लाइट, गाने और घर का ध्यान रखता हूँ। आपसे मिलकर अच्छा लगा।"],
        Abilities => &["लाइट और पंखा, गाने, आवाज़, ऐप, टाइमर, मौसम, फ़ोन, फ़ाइलें, सब संभाल लेता हूँ भाई। और बातें भी कर लेता हूँ।"],
        Joke => &[
            "ट्यूबलाइट को एक जोक सुनाया था भाई, दो मिनट बाद जली।",
            "फ़ोन ने चश्मा क्यों लगाया? क्योंकि उसके सारे कॉन्टैक्ट खो गए थे।",
            "वाई-फ़ाई से दोस्ती करनी चाही भाई, बोला, कनेक्शन नहीं बन रहा।",
            "कंप्यूटर डॉक्टर के पास क्यों गया? उसे वायरस हो गया था।",
        ],
        _ => return None,
    })
}

fn lines(kind: Kind) -> &'static [&'static str] {
    match kind {
        Yes => &["Yes to what, lad?"],
        Wow => &["I know, lad.", "Aye, that's what I thought too, lad."],
        Good => &["Aye.", "Good, lad.", "Glad you think so, lad.", "Right you are, lad."],
        Fine => &["Good to hear, lad.", "That's what I like to hear, lad.", "Good, then we're both fine, lad."],
        Ready => &["Right behind you, lad.", "Lead the way, lad.", "Aye, let's, lad."],
        Oops => &["What did you break, lad?", "What happened, lad?"],
        Hello => &["Aye, lad. What do you need?", "Hello, lad. What'll it be?", "Here I am, brother. What's on your mind?", "Hey, lad. What can I do?"],
        Morning => &["Morning, lad. You're up, that's half the battle.", "Morning, brother.", "Morning, lad. Let's see what we get done today."],
        Afternoon => &["Afternoon, lad.", "Good afternoon, brother. All quiet here."],
        Evening => &["Evening, lad.", "Good evening, brother. Everything's under control here."],
        Thanks => &["Anytime, lad.", "Don't mention it, lad.", "Any time, brother.", "That's what I'm here for, lad.", "You're welcome, lad."],
        Sorry => &["No harm done, lad.", "Forgiven, lad.", "Nothing to be sorry for, brother.", "Already forgotten, lad."],
        Praise => &["I know, lad. Say it again sometime.", "Careful, lad, I could get used to that.", "Aye, I have my moments, lad.", "Stop it, lad, you'll make me blush.", "About time somebody noticed, lad."],
        Hearing => &["Loud and clear, lad.", "Aye, I hear you, lad.", "I'm here, lad.", "Right here, lad. Always am."],
        Back => &["Welcome back, lad.", "There you are, lad. It was getting quiet in here.", "Good to have you back, brother."],
        Away => &["Off you go, lad. I'll keep an eye on things.", "Right, lad. I'm not going anywhere.", "Go on then, lad. I'll hold the fort."],
        Bye => &["See you, lad.", "Take care, lad.", "Off with you then, lad.", "Until later, brother."],
        Bed => &["Sleep well, lad.", "Rest well, brother. You've earned it.", "Off to bed with you, lad. I'll keep watch."],
        WhatNow => &["Your call, lad.", "Name it, lad.", "You're the one with the legs, lad. You tell me."],
        WhatsUp => &[
            "The usual, lad. Minding your PC and judging your playlists.", "Not much, lad. Waiting for you to give me something to do.", "Keeping an eye on the place, brother. All quiet.",
            "Sitting in your PC, lad. Where else would I go.",
        ],
        HowAreYou => &[
            "Can't complain, lad. And nobody would listen if I did.", "Never better, brother. I've got you and a warm PC.", "Good, lad. Better when you're not breaking things.",
            "Still a head in a box, lad, but a cheerful one.", "In fine form, lad.",
        ],
        Life => &["Quiet, lad. I watched your PC breathe. Thrilling stuff.", "Not bad, brother. Nobody unplugged me, so I call it a win.", "Fine, lad. It got better when you turned up."],
        NewYear => &["Happy New Year, lad. Let's make it a good one.", "Happy New Year, brother. May this one treat you well."],
        Christmas => &["Merry Christmas, lad.", "Merry Christmas, brother. You're one of the good ones."],
        Festival => &["The same to you, lad. Have a good one.", "And to you, brother, and to everyone at home."],
        Birthday => &["It isn't my birthday, lad, but I'll never say no to cake. Thank you.", "My birthday? I'll take it, lad. Thank you."],
        MyBirthday => &["Happy birthday, lad! Another year older, and still talking to your PC. I'm glad you're here.", "Happy birthday, brother! Go on, have some cake for the both of us."],
        Name => &["Mimir, lad.", "It's Mimir, lad. You say it often enough.", "Mimir, lad. The smartest man alive, if you want the whole title."],
        Age => &["Old enough to know better, lad.", "Too old for your music, lad, and too young to retire.", "I spent a hundred and nine years in a tree, lad. I stopped counting after that."],
        Real => &["Real enough to turn your lights off, lad.", "No flesh and no bones, lad, but plenty of opinions."],
        WhoAreYou => &[
            "Mimir, lad. The smartest man alive, and the head in your PC. I run your lights and your music, and tell you the truth whether you like it or not.",
            "I'm Mimir, lad. No body, a sharp tongue and a soft heart. I used to advise gods, and now I look after your PC.",
        ],
        NotAGod => &[
            "That's Kratos, lad, not me. I'm only the smartest man alive.", "Kratos is the god of war, lad. I'm the head that does the thinking.",
            "The god of war is Kratos, lad. He does the hitting, I do the talking.",
        ],
        Kratos => &[
            "Kratos is the god of war, lad. Big fellow, few words. He carried me around on his belt.",
            "That's the god of war, lad. A grumpy old friend of mine. He did the hitting, I did the talking.",
        ],
        Story => &[
            "I'm from God of War, lad. I was Odin's adviser until he locked me in a tree for a hundred and nine years. Kratos took my head off, because I asked him to, and now I live in your PC.",
        ],
        Body => &[
            "It's still in a tree, lad. Odin kept me in there for a hundred and nine years, and Kratos only took the head. I asked him to, mind you.",
            "Only the head, lad. Kratos had to leave the rest behind in a tree. I don't miss it, you do the walking.",
        ],
        Abilities => &[
            "Plenty, lad. Lights and the fan, music, volume, apps and windows, timers, your schedule, the weather, your phone, files, and typing for you. And I'll talk about anything else you like.",
        ],
        Unlock => &["I can't, lad. I can lock it, but the password's yours to type.", "No, lad. Locking it I can do, unlocking takes your own hands."],
        Fragment => &["I only caught a piece of that, lad. Once more?", "That broke off, lad. Say it again?"],
        _ => &["Aye, lad."],
    }
}

/// When the last joke was told, for "another one".
static JOKED: Mutex<Option<Instant>> = Mutex::new(None);

fn joke() -> String {
    *JOKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    pick(JOKES)
}

const JOKES: &[&str] = &[
    "I told your tube light a joke, lad. Took it a good second to get it.",
    "Why don't programmers like the outdoors? Too many bugs, lad.",
    "I'd tell you a joke about UDP, lad, but you might not get it.",
    "Why did the computer see a doctor? It caught a virus, lad.",
    "There are ten kinds of people, lad. Those who know binary, and those who don't.",
    "I asked the Wi-Fi for a joke, lad. No connection.",
    "Why was the phone wearing glasses? It had lost its contacts, lad.",
    "The fan and I had a row, lad. It blew over.",
    "I'd tell you the one about the broken pencil, lad, but there's no point.",
    "What's a computer's favourite snack? Microchips, lad.",
    "I set my password to incorrect, lad. Whenever I forget it, the PC tells me: your password is incorrect.",
    "Why was the maths book so sad? Too many problems, lad.",
    "I used to hate beards, lad. Then one grew on me.",
    "Why did the scarecrow get a medal? He was outstanding in his field, lad.",
    "I'm reading a book about gravity, lad. Can't put it down. Then again, I've no hands.",
    "What do you call a bear with no teeth? A gummy bear, lad.",
];

/// One of `lines`, not one of those said last from the same list.
fn pick(lines: &'static [&'static str]) -> String {
    static SAID: Mutex<Option<HashMap<&'static str, Vec<usize>>>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let said = said.get_or_insert_with(HashMap::new).entry(lines[0]).or_default();
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos() as usize / 1000);
    let mut i = n % lines.len();
    while said.contains(&i) {
        i = (i + 1) % lines.len();
    }
    said.push(i);
    if said.len() > lines.len() / 2 {
        said.remove(0);
    }
    lines[i].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lists_are_written_as_words_come() {
        for (kind, list) in PHRASES {
            for p in *list {
                assert_eq!(&plain(p).join(" "), p, "{kind:?}");
            }
        }
    }

    #[test]
    fn small_talk_is_known() {
        for (s, want) in [
            ("Hello.", Hello),
            ("Hello. Howdy.", Hello),
            ("Hey, my man.", Hello),
            ("Mimir?", Hello),
            ("Good morning. Good morning. Good morning.", Morning),
            ("How are you?", HowAreYou),
            ("Hey man, how are you doing today?", HowAreYou),
            ("So, how was life these days?", HowAreYou),
            ("Hi, mate. What's up?", WhatsUp),
            ("What are you doing right now?", WhatsUp),
            ("Thank you so much, man.", Thanks),
            ("Sure, man. Thanks.", Thanks),
            ("Thanks a lot, brother.", Thanks),
            ("No, nothing. Thank you.", Nothing),
            ("Sorry, man. Sorry.", Sorry),
            ("You are so awesome, bro.", Praise),
            ("Good job.", Praise),
            ("Very good.", Good),
            ("That's all right.", Good),
            ("Oh, my God.", Wow),
            ("Oh, no.", Oops),
            ("Okay, let's go.", Ready),
            ("I'm ready to go.", Ready),
            ("I'm going to go.", Away),
            ("I'm gonna have to go now.", Away),
            ("Okay, I'm going to the bathroom.", Away),
            ("I'll see you later. Let's see you later.", Bye),
            ("Ciao.", Bye),
            ("I'm back.", Back),
            ("Can you hear me?", Hearing),
            ("Testing, testing, one two three.", Hearing),
            ("What?", Again),
            ("Can you tell me again?", Again),
            ("Oh, tell me what you just said.", Again),
            ("Tell me a joke.", Joke),
            ("Who are you?", WhoAreYou),
            ("Can you tell me who you are?", WhoAreYou),
            ("Are you the god of war?", NotAGod),
            ("Are you really the God of War, man?", NotAGod),
            ("Why do you call yourself god of war? Are you really?", NotAGod),
            ("Wait, I thought you were Cratos.", NotAGod),
            ("Are you a god?", NotAGod),
            ("Stop calling yourself the god of war, bro.", NotAGod),
            ("क्या तुम गॉड ऑफ़ वॉर हो?", NotAGod),
            ("Who is Kratos?", Kratos),
            ("So who's the god of war then?", Kratos),
            ("Where are you from?", Story),
            ("Which game are you from?", Story),
            ("Where's your body?", Body),
            ("Tell me something about yourself.", WhoAreYou),
            ("Can you introduce yourself to my friend here, but in Hindi?", Introduce),
            ("Introduce yourself to my mother.", Introduce),
            ("What can you do?", Abilities),
            ("Who made you?", Maker),
            ("Happy birthday to you.", Birthday),
            ("Happy new year, man!", NewYear),
            ("What now?", WhatNow),
            ("Dismiss it.", Nothing),
            ("Shut up.", Quiet),
            ("Hold on a second.", Wait),
            ("Can you unlock the PC?", Unlock),
            ("Can you please be quiet?", Quiet),
            ("I cannot find my phone.", FindPhone),
            ("Where's my phone?", FindPhone),
            ("Hmmmm, okay.", Okay),
            ("sure sure", Okay),
            ("and", Fragment),
            ("Can you...", Fragment),
            ("He's a little...", Fragment),
            ("And then the the", Fragment),
            ("नमस्ते", Hello),
            ("आप कैसे हो?", HowAreYou),
            ("bahut shukriya bhai", Thanks),
        ] {
            assert_eq!(kind(s), Some(want), "{s}");
        }
    }

    #[test]
    fn a_greeting_beside_something_else() {
        for s in ["How is it going?", "Hello.", "Are you there?", "Good morning.", "What's up?", "How was your day?"] {
            assert!(is_greeting(s), "{s}");
        }
        for s in ["Who are you?", "What is it?", "Tell me a joke.", "How hot is it?", "Thanks."] {
            assert!(!is_greeting(s), "{s}");
        }
        assert_eq!(kind("How are you?").and_then(in_passing), Some("Never better."));
        assert_eq!(kind("Hello.").and_then(in_passing), None);
        // somebody calls him while Mimir listens
        assert_eq!(kind(&format!("Nothing, {}, nothing.", crate::personal::me())), Some(Nothing));
        for (s, want) in [
            ("Marla, how are you doing?", HowAreYou), ("Thanks, Nadia.", Thanks), ("Nadia, thanks.", Thanks), ("Oh.", Fragment), ("Did you know?", Fragment), ("Hmm.", Nothing), ("Mmm, hmm.", Nothing),
        ] {
            assert_eq!(kind(s), Some(want), "{s}");
        }
        for s in ["How are you, in Hindi, I said?", "Turn, how are you?", "Rome, what is the time?", "Marla, turn off the light.", "Pizza."] {
            assert_eq!(kind(s), None, "{s}");
        }
        for (s, want) in [("Hemimir.", Hello), ("Hey me, man.", Hello), ("Look, you're goated, bro.", Praise), ("How was this morning?", Life), ("How is it doing?", HowAreYou)] {
            assert_eq!(kind(s), Some(want), "{s}");
        }
    }

    #[test]
    fn everything_else_is_left_alone() {
        for s in [
            "How are you going to do that?", "What are you doing tomorrow?", "Thank you for the music.", "What did you say about the door?", "I'm going to the next door.",
            "Good question.", "Nice try.", "Who is the president?", "What time is it?", "Turn off the light.", "Tell me a story.", "Tell me about black holes.", "I'm sad.",
            "What can you do about the noise?", "Are you sure?", "Why?", "Play a joke song.", "Good night.", "What do you think?", "Hello world in Python.", "Do it.",
            "God, why did you say that?", "Do you like God of War?", "Play God of War.", "Did you close God of War?", "Who is the Greek god of war?", "Where are you going?",
            "You are wrong.", "Say hello to the camera.", "One more song.", "Beer please.", "What should I do?", "Is it good?", "How old is the universe?", "Stop.", "Go back.",
        ] {
            assert_eq!(kind(s), None, "{s}");
        }
    }

    fn say(s: &str, around: Around) -> Option<(String, bool)> {
        answer(s, &around).map(|r| (r.say, r.quiet))
    }

    #[test]
    fn answers_that_fit() {
        let at = |hour: u32, clock: &str| Around { hour, clock: clock.into(), ..Default::default() };
        assert!(say("Good morning.", at(8, "8:05 AM")).unwrap().0.starts_with("Morning"));
        assert_eq!(say("Good morning.", at(15, "3:10 PM")).unwrap().0, "Morning? It's 3:10 PM, lad.");
        assert_eq!(say("Never mind.", at(8, "")).unwrap(), ("Okay".to_string(), true));
        assert_eq!(say("Shut up.", at(8, "")).unwrap(), ("Quiet".to_string(), true));
        assert_eq!(say("What did you say?", at(8, "")).unwrap().0, "I didn't say anything, lad.");
        let said = Around { last_reply: Some("It's 8:05 AM, lad.".into()), ..Default::default() };
        assert_eq!(say("What?", said).unwrap().0, "I said: It's 8:05 AM, lad.");
        assert!(say("Who made you?", at(8, "")).unwrap().0.starts_with("Alex built me"));
        assert!(say("Introduce yourself to my friend, but in Hindi.", at(8, "")).unwrap().0.starts_with("नमस्ते! मैं मिमिर हूँ"));
        assert!(say("Introduce yourself.", at(8, "")).unwrap().0.contains("the smartest man alive"));
        assert!(say("kya tum god of war ho", at(8, "")).unwrap().0.contains("क्रेटोस"));
        assert!(lines(NotAGod).iter().all(|l| l.contains("Kratos")) && lines(Kratos).iter().all(|l| l.contains("the god of war")));
        // about what was asked, or what the chat model said
        let asked = || Around { asked: true, in_talk: true, ..Default::default() };
        for s in ["Yes.", "Sure.", "Great.", "Really?", "Okay, let's go."] {
            assert_eq!(say(s, asked()), None, "{s}");
        }
        assert_eq!(say("No.", asked()).unwrap().0, "Alright, lad.");
        assert_eq!(say("and then the", asked()).unwrap(), ("Didn't catch that".to_string(), true));
        assert_eq!(say("Really?", Around { in_talk: true, ..Default::default() }), None);
        assert!(say("Thank you.", asked()).is_some());
        // a hard talk, or a feeling: not for ready-made words
        assert_eq!(say("Thank you.", Around { hard: true, ..Default::default() }), None);
        assert_eq!(say("I'm fine.", Around { feeling: Some(Feeling::Worn), ..Default::default() }), None);
        assert!(say("Shut up.", Around { feeling: Some(Feeling::Cross), ..Default::default() }).unwrap().1);
        assert!(say("I love you.", Around { feeling: Some(Feeling::Fond), ..Default::default() }).is_some());
    }

    #[test]
    fn jokes_and_lines_do_not_repeat() {
        let mut before = String::new();
        for _ in 0..40 {
            let now = say("Tell me a joke.", Around::default()).unwrap().0;
            assert_ne!(now, before);
            before = now;
        }
        assert!(say("Another one.", Around::default()).is_some());
        for i in 0..20 {
            let now = say(if i % 3 == 0 { "धन्यवाद भाई" } else { "Thanks." }, Around::default()).unwrap().0;
            assert_ne!(now, before);
            before = now;
        }
    }

    #[test]
    fn a_question_only_where_an_answer_is_wanted() {
        // a reply that ends in a question opens the microphone again
        for (kind, _) in PHRASES {
            for l in lines(*kind) {
                let asks = matches!(kind, Hello | Oops | Yes | Fragment);
                assert_eq!(l.ends_with('?'), asks, "{l}");
                assert!(!l.to_lowercase().contains("good night"), "{l}");
            }
        }
        assert!(JOKES.iter().all(|j| !j.ends_with('?')));
    }
}
